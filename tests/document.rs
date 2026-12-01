//! Document structure: xref variants, incremental updates, repair, page tree.

mod common;

use common::*;
use pdfrs::{Document, Error, ObjId, Object, ParseOptions, Rect};

#[test]
fn classic_xref_table() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Hello) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.version(), Some("1.7"));
    assert_eq!(doc.page_count().unwrap(), 1);
    assert_eq!(doc.catalog().unwrap().type_name(), Some(&b"Catalog"[..]));
}

#[test]
fn xref_stream_with_object_streams_and_predictor() {
    let pdf = text_document(&["BT /F1 12 Tf 72 720 Td (Compressed) Tj ET"]).build_compressed();
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.page_count().unwrap(), 1);
    assert_eq!(doc.extract_text().unwrap(), "Compressed");
}

#[test]
fn compressed_and_classic_layouts_give_identical_text() {
    let builder = text_document(&[
        "BT /F1 12 Tf 72 720 Td (Page one) Tj ET",
        "BT /F1 12 Tf 72 720 Td (Page two) Tj 0 -20 Td (more) Tj ET",
    ]);
    assert_eq!(extract(&builder.build()), extract(&builder.build_compressed()));
}

#[test]
fn incremental_update_overrides_older_objects() {
    let base = text_document(&["BT /F1 12 Tf 72 720 Td (Old text) Tj ET"]).build();
    // Find the content stream object (the first stream) and replace it.
    let doc = Document::parse(&base).unwrap();
    let page = doc.page(0).unwrap();
    let content_id = page.dict().get("Contents").unwrap().as_reference().unwrap();
    let new_content = b"BT /F1 12 Tf 72 720 Td (New text) Tj ET";
    let mut body = format!("<< /Length {} >>\nstream\n", new_content.len()).into_bytes();
    body.extend_from_slice(new_content);
    body.extend_from_slice(b"\nendstream");
    let updated = append_update(&base, &[(content_id.number, body)], 1);
    assert_eq!(extract(&updated), "New text");
    // The original revision is still readable from the base bytes.
    assert_eq!(extract(&base), "Old text");
}

#[test]
fn broken_startxref_offset_is_repaired() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Repaired) Tj ET");
    let idx = rfind_bytes(&pdf, b"startxref\n").unwrap() + "startxref\n".len();
    let end = idx + find_bytes(&pdf[idx..], b"\n").unwrap();
    let mut broken = pdf[..idx].to_vec();
    broken.extend_from_slice(b"999999");
    broken.extend_from_slice(&pdf[end..]);
    assert_eq!(extract(&broken), "Repaired");
}

#[test]
fn shifted_offsets_are_repaired() {
    // Junk inserted after the header invalidates every xref offset.
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Shifted) Tj ET");
    let mut shifted = pdf[..9].to_vec();
    shifted.extend_from_slice(b"% some junk that moves everything\n");
    shifted.extend_from_slice(&pdf[9..]);
    assert_eq!(extract(&shifted), "Shifted");
}

#[test]
fn missing_xref_and_trailer_are_repaired() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (No xref) Tj ET");
    let cut = find_bytes(&pdf, b"xref\n0").unwrap();
    assert_eq!(extract(&pdf[..cut]), "No xref");
}

#[test]
fn objects_in_object_streams_are_found_by_repair() {
    let pdf = text_document(&["BT /F1 12 Tf 72 720 Td (Deep repair) Tj ET"]).build_compressed();
    let cut = rfind_bytes(&pdf, b"startxref").unwrap();
    assert_eq!(extract(&pdf[..cut]), "Deep repair");
}

#[test]
fn wrong_stream_length_is_tolerated() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(HELVETICA);
    let content = b"BT /F1 12 Tf 72 720 Td (Bad length) Tj ET";
    let mut body = b"<< /Length 3 >>\nstream\n".to_vec();
    body.extend_from_slice(content);
    body.extend_from_slice(b"\nendstream");
    let content_num = b.reserve();
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content_num} 0 R >>"
    ));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    // Raw object body (dictionary + stream) written as a plain object.
    b.set(content_num, std::str::from_utf8(&body).unwrap());
    b.root(catalog);
    assert_eq!(extract(&b.build()), "Bad length");
}

#[test]
fn indirect_stream_length() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(HELVETICA);
    let content = b"BT /F1 12 Tf 72 720 Td (Indirect length) Tj ET";
    let len = b.add(&content.len().to_string());
    let mut body = format!("<< /Length {len} 0 R >>\nstream\n").into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(b"\nendstream");
    let content_num = b.add(std::str::from_utf8(&body).unwrap());
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content_num} 0 R >>"
    ));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    assert_eq!(extract(&b.build()), "Indirect length");
}

#[test]
fn nested_page_tree_with_inheritance() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let root = b.reserve();
    let inner = b.reserve();
    let font = b.add(HELVETICA);
    let page = |b: &mut PdfBuilder, parent: u32, text: &str, extra: &str| {
        let c = b.add_stream("", format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET").as_bytes());
        b.add(&format!(
            "<< /Type /Page /Parent {parent} 0 R /Contents {c} 0 R {extra} >>"
        ))
    };
    let p1 = page(&mut b, inner, "one", "");
    let p2 = page(&mut b, inner, "two", "/Rotate 90");
    let p3 = page(&mut b, root, "three", "/MediaBox [0 0 100 200]");
    b.set(catalog, &format!("<< /Type /Catalog /Pages {root} 0 R >>"));
    // Resources and MediaBox are inherited from the root node.
    b.set(
        root,
        &format!(
            "<< /Type /Pages /Kids [{inner} 0 R {p3} 0 R] /Count 3 /MediaBox [0 0 595 842] /Resources << /Font << /F1 {font} 0 R >> >> >>"
        ),
    );
    b.set(
        inner,
        &format!("<< /Type /Pages /Parent {root} 0 R /Kids [{p1} 0 R {p2} 0 R] /Count 2 >>"),
    );
    b.root(catalog);

    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.page_count().unwrap(), 3);
    assert_eq!(doc.page(0).unwrap().media_box(), Rect::new(0.0, 0.0, 595.0, 842.0));
    assert_eq!(doc.page(1).unwrap().rotation(), 90);
    assert_eq!(doc.page(2).unwrap().media_box(), Rect::new(0.0, 0.0, 100.0, 200.0));
    assert!(doc.page(0).unwrap().resources().is_some());
    assert_eq!(doc.extract_text().unwrap(), "one\x0Ctwo\x0Cthree");
}

#[test]
fn page_tree_cycle_terminates() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let root = b.reserve();
    let c = b.add_stream("", b"");
    let page = b.add(&format!("<< /Type /Page /Parent {root} 0 R /Contents {c} 0 R >>"));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {root} 0 R >>"));
    // The root lists itself as a kid.
    b.set(
        root,
        &format!("<< /Type /Pages /Kids [{page} 0 R {root} 0 R] /Count 2 >>"),
    );
    b.root(catalog);
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.page_count().unwrap(), 1);
}

#[test]
fn page_out_of_range() {
    let pdf = single_page("");
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.page(5).unwrap_err(), Error::PageOutOfRange { index: 5, count: 1 });
}

#[test]
fn missing_objects_resolve_to_null() {
    let pdf = single_page("");
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.resolve(ObjId::new(9999, 0)).unwrap(), Object::Null);
}

#[test]
fn encrypted_documents_are_rejected_explicitly() {
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Secret) Tj ET"]);
    b.trailer_extra("/Encrypt << /Filter /Standard /V 1 /R 2 >>");
    assert_eq!(Document::parse(&b.build()).unwrap_err(), Error::Encrypted);
    assert_eq!(Document::parse(&b.build_compressed()).unwrap_err(), Error::Encrypted);
}

#[test]
fn not_a_pdf() {
    assert!(Document::parse(b"").is_err());
    assert!(Document::parse(b"hello world, definitely not a PDF").is_err());
}

#[test]
fn decompression_limit_is_enforced() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let big = vec![b' '; 4 << 20];
    let content = b.add_flate_stream("", &big);
    let page = b.add(&format!("<< /Type /Page /Parent {tree} 0 R /Contents {content} 0 R >>"));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    let pdf = b.build();

    let doc = Document::parse_with(&pdf, ParseOptions::default().with_max_decoded_stream_size(1 << 20)).unwrap();
    let err = doc.extract_text().unwrap_err();
    assert!(matches!(err, Error::LimitExceeded(_)), "{err:?}");
    // With the default limit it works (the page is blank).
    assert_eq!(extract(&pdf), "");
}

#[test]
fn decode_stream_applies_filters() {
    let mut b = text_document(&[""]);
    let id = b.add_flate_stream("/Custom true", b"payload");
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    let obj = doc.resolve(ObjId::new(id, 0)).unwrap();
    let stream = obj.as_stream().unwrap();
    assert_eq!(stream.dict.get("Custom"), Some(&Object::Boolean(true)));
    assert_eq!(&*doc.decode_stream(stream).unwrap(), b"payload");
}
