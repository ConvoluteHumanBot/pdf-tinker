//! Text location and search. Expected boxes are computed from the
//! Helvetica metrics (widths in 1/1000 em), font size and position, with
//! ascent 0.8 and descent 0.2 of the font size.

mod common;

use common::*;
use pdfrs::Document;
use pdfrs::text::{ReadingOrder, SearchOptions, TextExtractor, TextOptions};

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn search(pdf: &[u8], query: &str, options: &SearchOptions) -> Vec<pdfrs::text::TextMatch> {
    let doc = Document::parse(pdf).unwrap();
    TextExtractor::new(&doc).search(query, options).unwrap()
}

#[test]
fn match_location_is_exact() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (Hello World) Tj ET");
    let matches = search(&pdf, "world", &SearchOptions::default());
    assert_eq!(matches.len(), 1);
    let m = &matches[0];
    assert_eq!(m.page, 0);
    assert_eq!(m.text, "World");
    assert_eq!(m.rects.len(), 1);
    // "Hello " = 722+556+222+222+556+278 = 2556 -> starts at 72 + 25.56.
    // "World"  = 944+556+333+222+556     = 2611 -> 26.11 wide.
    let b = m.bbox;
    assert!(close(b.x0, 97.56), "{b:?}");
    assert!(close(b.x1, 97.56 + 26.11), "{b:?}");
    assert!(close(b.y0, 718.0) && close(b.y1, 728.0), "{b:?}");
}

#[test]
fn case_sensitivity() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (Hello World) Tj ET");
    assert_eq!(search(&pdf, "WORLD", &SearchOptions::default()).len(), 1);
    let exact = SearchOptions::default().with_case_sensitive(true);
    assert!(search(&pdf, "WORLD", &exact).is_empty());
    assert_eq!(search(&pdf, "World", &exact).len(), 1);
}

#[test]
fn whole_word_matching() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (cat concatenate cat. scat_x) Tj ET");
    assert_eq!(search(&pdf, "cat", &SearchOptions::default()).len(), 4);
    let words = SearchOptions::default().with_whole_word(true);
    let found = search(&pdf, "cat", &words);
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|m| m.text == "cat"));
}

#[test]
fn phrases_match_across_lines_with_one_rect_per_line() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (the quick brown) Tj 0 -14 Td (fox jumps) Tj ET");
    let matches = search(&pdf, "brown fox", &SearchOptions::default());
    assert_eq!(matches.len(), 1);
    let m = &matches[0];
    assert_eq!(m.text, "brown\nfox", "original line break is kept");
    assert_eq!(m.rects.len(), 2);
    assert!(m.rects[0].y0 > m.rects[1].y0, "first rect is on the upper line");
    assert!(close(m.rects[1].x0, 72.0), "second line starts at the margin");
    assert!(close(m.bbox.y1, m.rects[0].y1) && close(m.bbox.y0, m.rects[1].y0));
    // Extra spaces in the query are irrelevant.
    assert_eq!(search(&pdf, "  brown    fox ", &SearchOptions::default()).len(), 1);
}

#[test]
fn multiple_matches_across_pages() {
    let pdf = text_document(&[
        "BT /F1 10 Tf 72 720 Td (alpha beta alpha) Tj ET",
        "BT /F1 10 Tf 72 720 Td (gamma) Tj ET",
        "BT /F1 10 Tf 72 720 Td (alpha) Tj ET",
    ])
    .build();
    let matches = search(&pdf, "alpha", &SearchOptions::default());
    let pages: Vec<usize> = matches.iter().map(|m| m.page).collect();
    assert_eq!(pages, [0, 0, 2]);
    assert!(matches[0].bbox.x0 < matches[1].bbox.x0);
    // The convenience method gives the same result.
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.search("alpha").unwrap(), matches);
}

#[test]
fn matches_are_not_overlapping() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (aaaa) Tj ET");
    assert_eq!(search(&pdf, "aa", &SearchOptions::default()).len(), 2);
}

#[test]
fn ligatures_match_their_letters() {
    // Code 0xAE is the "fi" ligature (U+FB01) in StandardEncoding.
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (\\256t) Tj ET");
    let matches = search(&pdf, "fit", &SearchOptions::default());
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].text, "\u{FB01}t");
    // Searching inside the ligature returns the whole ligature glyph.
    let inner = search(&pdf, "i", &SearchOptions::default());
    assert_eq!(inner.len(), 1);
    assert!(close(inner[0].bbox.x0, 72.0));
}

#[test]
fn search_follows_the_reading_order() {
    let pdf = single_page("BT /F1 10 Tf 72 700 Td (key bottom) Tj ET BT /F1 10 Tf 72 720 Td (key top) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let positional = TextExtractor::new(&doc)
        .search("key", &SearchOptions::default())
        .unwrap();
    assert!(positional[0].bbox.y0 > positional[1].bbox.y0, "top match first");
    let stream = TextOptions::default().with_reading_order(ReadingOrder::ContentStream);
    let in_stream = TextExtractor::with_options(&doc, stream)
        .search("key", &SearchOptions::default())
        .unwrap();
    assert!(in_stream[0].bbox.y0 < in_stream[1].bbox.y0, "drawing order");
}

#[test]
fn rotated_text_boxes() {
    let pdf = single_page("BT /F1 10 Tf 0 1 -1 0 100 100 Tm (Vertical) Tj ET");
    let m = &search(&pdf, "vertical", &SearchOptions::default())[0];
    assert!(m.bbox.height() > m.bbox.width(), "{:?}", m.bbox);
    assert!(close(m.bbox.y0, 100.0));
}

#[test]
fn form_fields_are_not_searched() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(HELVETICA);
    let resources = format!("<< /Font << /F1 {font} 0 R >> >>");
    let ap = b.add_stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources {resources}"),
        b"BT /F1 10 Tf 2 5 Td (SECRET) Tj ET",
    );
    let widget = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /V (SECRET) /Rect [72 600 172 620] /AP << /N {ap} 0 R >> >>"
    ));
    let content = b.add_stream("", b"BT /F1 10 Tf 72 720 Td (public) Tj ET");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources {resources} /Contents {content} 0 R /Annots [{widget} 0 R] >>"
    ));
    b.set(
        catalog,
        &format!("<< /Type /Catalog /Pages {tree} 0 R /AcroForm << /Fields [{widget} 0 R] >> >>"),
    );
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    let pdf = b.build();
    assert!(search(&pdf, "secret", &SearchOptions::default()).is_empty());
    assert_eq!(search(&pdf, "public", &SearchOptions::default()).len(), 1);
}

#[test]
fn empty_queries_match_nothing() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (text) Tj ET");
    assert!(search(&pdf, "", &SearchOptions::default()).is_empty());
    assert!(search(&pdf, "   ", &SearchOptions::default()).is_empty());
    assert!(search(&pdf, "absent", &SearchOptions::default()).is_empty());
}

#[test]
fn page_glyphs_have_boxes() {
    let pdf = single_page("BT /F1 10 Tf 72 720 Td (Hi) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let glyphs = TextExtractor::new(&doc).page_glyphs(0).unwrap();
    let texts: Vec<&str> = glyphs.iter().map(|g| g.text.as_str()).collect();
    assert_eq!(texts, ["H", "i"]);
    let (h, i) = (glyphs[0].bbox, glyphs[1].bbox);
    assert!(close(h.x0, 72.0) && close(h.x1, 79.22), "{h:?}"); // H = 722
    assert!(close(i.x0, 79.22) && close(i.x1, 81.44), "{i:?}"); // i = 222
    assert!(close(h.y0, 718.0) && close(h.y1, 728.0));
    assert_eq!(glyphs[0].font_size, 10.0);
    assert_eq!(glyphs[0].angle, 0.0);
}

#[test]
fn search_text_matches_extracted_text() {
    // Every word of the extracted text must be findable at least once.
    let pdf = single_page(
        "BT /F1 10 Tf 72 720 Td [(Kerned) -250 (words)] TJ 0 -14 Td (second line here) Tj ET BT /F1 8 Tf 300 720 Td (aside) Tj ET",
    );
    let doc = Document::parse(&pdf).unwrap();
    let text = doc.extract_text().unwrap();
    for word in text.split_whitespace() {
        assert!(!doc.search(word).unwrap().is_empty(), "word {word:?} not found");
    }
}
