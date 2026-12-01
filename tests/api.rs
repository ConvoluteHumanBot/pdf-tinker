//! Public API contract.
//!
//! These tests use only the public API, so removing or changing a public
//! item breaks compilation here. They also pin down trait implementations
//! that callers rely on (thread safety, error handling). If a change here
//! is intentional, it is a breaking change: bump the version accordingly.

mod common;

use pdfrs::content::{ContentSink, GlyphInfo, Operation, operations};
use pdfrs::text::{
    PAGE_SEPARATOR, ReadingOrder, SearchOptions, TextExtractor, TextGlyph, TextMatch, TextOptions, TextSpan,
};
use pdfrs::{Dict, Document, Error, Matrix, Name, ObjId, Object, Page, ParseOptions, PdfString, Point, Rect, Stream};

fn assert_send_sync<T: Send + Sync>() {}
fn assert_error<T: std::error::Error + Send + Sync + 'static>() {}

#[test]
fn thread_safety_and_error_traits() {
    assert_send_sync::<Document<'static>>();
    assert_send_sync::<Page<'static>>();
    assert_send_sync::<Object<'static>>();
    assert_send_sync::<TextSpan>();
    assert_send_sync::<TextMatch>();
    assert_send_sync::<TextGlyph>();
    assert_error::<Error>();
}

#[test]
fn document_can_be_shared_across_threads() {
    let pdf = common::text_document(&[
        "BT /F1 12 Tf 72 720 Td (one) Tj ET",
        "BT /F1 12 Tf 72 720 Td (two) Tj ET",
    ])
    .build_compressed();
    let doc = Document::parse(&pdf).unwrap();
    let texts: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..2)
            .map(|i| {
                let doc = &doc;
                s.spawn(move || doc.extract_page_text(i).unwrap())
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(texts, ["one", "two"]);
}

#[test]
fn option_builders() {
    let parse = ParseOptions::default().with_max_decoded_stream_size(1024);
    assert_eq!(parse.max_decoded_stream_size, 1024);
    let text = TextOptions::default()
        .with_reading_order(ReadingOrder::ContentStream)
        .with_invisible_text(false)
        .with_word_gap(0.3);
    assert_eq!(text.reading_order, ReadingOrder::ContentStream);
    assert!(!text.include_invisible);
    assert_eq!(text.word_gap, 0.3);
    assert_eq!(ReadingOrder::default(), ReadingOrder::Positional);
    assert_eq!(PAGE_SEPARATOR, '\x0C');
}

#[test]
fn object_model_is_constructible() {
    let mut dict = Dict::new();
    dict.insert(Name::new(&b"Type"[..]), Object::Name(Name::new(&b"Test"[..])));
    dict.insert(Name::new(&b"Ref"[..]), Object::Reference(ObjId::new(3, 0)));
    let stream = Stream::new(dict.clone(), &b"data"[..]);
    assert_eq!(stream.raw_data(), b"data");
    assert_eq!(dict.type_name(), Some(&b"Test"[..]));
    assert_eq!(Object::String(PdfString::new(&b"x"[..])).as_string(), Some(&b"x"[..]));
    let owned: Object<'static> = Object::Dictionary(dict).into_owned();
    assert!(owned.as_dict().is_some());
}

#[test]
fn geometry_types() {
    let m = Matrix::translate(1.0, 2.0);
    assert_eq!(m.transform(0.0, 0.0), Point::new(1.0, 2.0));
    assert_eq!(Rect::new(1.0, 1.0, 0.0, 0.0).width(), 1.0);
}

#[test]
fn content_operations_are_public() {
    let ops: Vec<Operation<'_>> = operations(b"1 0 0 1 0 0 cm").collect();
    assert_eq!(ops[0].operator, b"cm");
    assert_eq!(ops[0].operands.len(), 6);
}

#[test]
fn custom_sinks_compile_with_default_methods() {
    struct Counter(usize);
    impl ContentSink for Counter {
        fn glyph(&mut self, _glyph: &GlyphInfo<'_>) {
            self.0 += 1;
        }
    }
    let mut c = Counter(0);
    c.begin_text();
    c.end_text();
    assert_eq!(c.0, 0);
}

#[test]
fn extractor_api() {
    let pdf = common::single_page("BT /F1 12 Tf 72 720 Td (api) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let mut ex = TextExtractor::new(&doc);
    assert_eq!(ex.page_text(0).unwrap(), "api");
    assert_eq!(ex.page_spans(0).unwrap()[0].text, "api");
    assert_eq!(ex.document_text().unwrap(), "api");
    assert_eq!(ex.options().word_gap, TextOptions::default().word_gap);
}

#[test]
fn search_api() {
    let pdf = common::single_page("BT /F1 12 Tf 72 720 Td (find me) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let options = SearchOptions::default()
        .with_case_sensitive(false)
        .with_whole_word(true);
    assert!(!options.case_sensitive && options.whole_word);
    let mut ex = TextExtractor::new(&doc);
    let found: Vec<TextMatch> = ex.search("me", &options).unwrap();
    let m = &found[0];
    let (_page, _text, _rects, _bbox): (usize, &String, &Vec<Rect>, Rect) = (m.page, &m.text, &m.rects, m.bbox);
    assert_eq!(ex.search_page(0, "find", &SearchOptions::default()).unwrap().len(), 1);
    let glyphs: Vec<TextGlyph> = ex.page_glyphs(0).unwrap();
    let g = &glyphs[0];
    let (_text, _bbox, _size, _angle): (&String, Rect, f64, f64) = (&g.text, g.bbox, g.font_size, g.angle);
    assert_eq!(doc.search("find").unwrap().len(), 1);
}

#[test]
fn errors_display_meaningfully() {
    let e = Error::PageOutOfRange { index: 3, count: 1 };
    assert_eq!(e.to_string(), "page index 3 out of range (document has 1 pages)");
}
