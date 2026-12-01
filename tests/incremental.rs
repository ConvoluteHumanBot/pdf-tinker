//! Incremental updates: the original bytes are kept, a new revision is
//! appended and chained to the previous one.

mod common;

use common::*;
use pdfrs::write::IncrementalUpdate;
use pdfrs::{Dict, Document, Error, Name, ObjId, Object, Stream};

fn content_id(doc: &Document<'_>) -> ObjId {
    doc.page(0)
        .unwrap()
        .dict()
        .get("Contents")
        .unwrap()
        .as_reference()
        .unwrap()
}

fn content_stream(text: &str) -> Object<'static> {
    let data = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET").into_bytes();
    Object::Stream(Stream::new(Dict::new(), data))
}

fn page_text(pdf: &[u8]) -> String {
    Document::parse(pdf).unwrap().extract_text().unwrap()
}

#[test]
fn replaced_object_shadows_the_old_revision() {
    for compressed in [false, true] {
        let builder = text_document(&["BT /F1 12 Tf 72 720 Td (Old) Tj ET"]);
        let base = if compressed {
            builder.build_compressed()
        } else {
            builder.build()
        };
        let doc = Document::parse(&base).unwrap();
        let mut update = IncrementalUpdate::new(&doc).unwrap();
        update.set(content_id(&doc), content_stream("New"));
        let updated = update.write().unwrap();

        assert!(updated.starts_with(&base), "original bytes are untouched");
        assert_eq!(page_text(&updated), "New");
        assert_eq!(page_text(&base), "Old");
        assert!(!Document::parse(&updated).unwrap().is_repaired());
    }
}

#[test]
fn update_can_be_written_as_appended_bytes() {
    for compressed in [false, true] {
        let builder = text_document(&["BT /F1 12 Tf 72 720 Td (Old) Tj ET"]);
        let base = if compressed {
            builder.build_compressed()
        } else {
            builder.build()
        };
        let doc = Document::parse(&base).unwrap();
        let mut update = IncrementalUpdate::new(&doc).unwrap();
        update.set(content_id(&doc), content_stream("New"));
        let whole = update.write().unwrap();
        let appended = update.write_appended().unwrap();
        // Offsets in the appended revision are absolute: appending it to
        // the original file gives the same document.
        assert_eq!([&base[..], &appended].concat(), whole);
        assert_eq!(page_text(&whole), "New");
        assert!(!Document::parse(&whole).unwrap().is_repaired());
    }
}

#[test]
fn section_kind_matches_the_original() {
    let builder = text_document(&["BT /F1 12 Tf 72 720 Td (x) Tj ET"]);
    for (base, expect_stream) in [(builder.build(), false), (builder.build_compressed(), true)] {
        let doc = Document::parse(&base).unwrap();
        let mut update = IncrementalUpdate::new(&doc).unwrap();
        update.add(Object::Integer(1));
        let updated = update.write().unwrap();
        let appended = String::from_utf8_lossy(&updated[base.len()..]).into_owned();
        assert_eq!(appended.contains("/Type /XRef"), expect_stream, "{appended}");
        assert_eq!(appended.contains("\nxref\n"), !expect_stream, "{appended}");
        let prev = rfind_bytes(&base, b"startxref").map(|i| {
            let tail = String::from_utf8_lossy(&base[i + 9..]).into_owned();
            tail.split_whitespace().next().unwrap().to_owned()
        });
        assert!(appended.contains(&format!("/Prev {}", prev.unwrap())), "{appended}");
    }
}

#[test]
fn new_objects_get_fresh_numbers_and_resolve() {
    let base = single_page("");
    let doc = Document::parse(&base).unwrap();
    let size = doc.trailer().get_i64("Size").unwrap() as u32;
    let mut update = IncrementalUpdate::new(&doc).unwrap();
    let a = update.add(Object::Integer(7));
    let b = update.allocate();
    let mut dict = Dict::new();
    dict.insert(Name::new(&b"Next"[..]), Object::Reference(a));
    update.set(b, Object::Dictionary(dict));
    assert_eq!((a.number, b.number), (size, size + 1));

    let updated = update.write().unwrap();
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(doc.resolve(a).unwrap(), Object::Integer(7));
    let d = doc.resolve(b).unwrap();
    assert_eq!(d.as_dict().unwrap().get("Next"), Some(&Object::Reference(a)));
    assert_eq!(doc.trailer().get_i64("Size"), Some(i64::from(size) + 2));
}

#[test]
fn updates_can_be_chained() {
    let mut pdf = single_page("BT /F1 12 Tf 72 720 Td (v0) Tj ET");
    for i in 1..=3 {
        let doc = Document::parse(&pdf).unwrap();
        let mut update = IncrementalUpdate::new(&doc).unwrap();
        update.set(content_id(&doc), content_stream(&format!("v{i}")));
        let next = update.write().unwrap();
        assert!(next.starts_with(&pdf));
        pdf = next;
    }
    assert_eq!(page_text(&pdf), "v3");
}

#[test]
fn unset_allocation_is_an_error() {
    let base = single_page("");
    let doc = Document::parse(&base).unwrap();
    let mut update = IncrementalUpdate::new(&doc).unwrap();
    update.allocate();
    assert!(matches!(update.write(), Err(Error::InvalidInput(_))));
}

#[test]
fn repaired_documents_cannot_be_updated() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (x) Tj ET");
    let cut = find_bytes(&pdf, b"xref\n0").unwrap();
    let doc = Document::parse(&pdf[..cut]).unwrap();
    assert!(doc.is_repaired());
    assert!(matches!(IncrementalUpdate::new(&doc), Err(Error::InvalidInput(_))));
}
