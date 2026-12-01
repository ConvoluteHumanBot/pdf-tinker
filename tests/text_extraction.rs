//! Text extraction behaviour. Each test pins down one rule so that a
//! regression points straight at its cause.

mod common;

use common::*;
use pdfrs::Document;
use pdfrs::text::{ReadingOrder, TextExtractor, TextOptions};

fn page_with_font(font_dict: &str, content: &[u8]) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(font_dict);
    let content = b.add_stream("", content);
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    b.build()
}

// ------------------------------------------------------------ basic showing

#[test]
fn simple_tj() {
    assert_eq!(
        extract(&single_page("BT /F1 12 Tf 72 720 Td (Hello World) Tj ET")),
        "Hello World"
    );
}

#[test]
fn empty_page() {
    assert_eq!(extract(&single_page("")), "");
}

#[test]
fn literal_string_escapes() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (a\\(b\\)c\\\\d\\101) Tj ET");
    assert_eq!(extract(&pdf), "a(b)c\\dA");
}

#[test]
fn hex_strings() {
    assert_eq!(
        extract(&single_page("BT /F1 12 Tf 72 720 Td <48656C6C6F> Tj ET")),
        "Hello"
    );
}

#[test]
fn tj_kerning_small_adjustments_do_not_split_words() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td [(Hel) -20 (lo) 30 (!)] TJ ET");
    assert_eq!(extract(&pdf), "Hello!");
}

#[test]
fn tj_large_adjustments_become_spaces() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td [(Hello) -250 (World)] TJ ET");
    assert_eq!(extract(&pdf), "Hello World");
}

#[test]
fn separately_positioned_words_get_a_space() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Hello) Tj ET BT /F1 12 Tf 120 720 Td (World) Tj ET");
    assert_eq!(extract(&pdf), "Hello World");
}

#[test]
fn word_and_character_spacing_operators() {
    // Tw widens the space; Tc spreads letters but stays below the word gap.
    let pdf = single_page("BT /F1 12 Tf 1 Tc 5 Tw 72 720 Td (two words) Tj ET");
    assert_eq!(extract(&pdf), "two words");
}

#[test]
fn quote_operators_move_to_next_line() {
    let pdf = single_page("BT /F1 12 Tf 14 TL 72 720 Td (first) Tj (second) ' 2 1 (third) \" ET");
    assert_eq!(extract(&pdf), "first\nsecond\nthird");
}

// ------------------------------------------------------------------- lines

#[test]
fn lines_from_td_and_t_star() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Line one) Tj 0 -14 Td (Line two) Tj 14 TL T* (Line three) Tj ET");
    assert_eq!(extract(&pdf), "Line one\nLine two\nLine three");
}

#[test]
fn text_matrix_positions() {
    let pdf = single_page("BT /F1 1 Tf 12 0 0 12 72 720 Tm (Top) Tj 12 0 0 12 72 700 Tm (Bottom) Tj ET");
    assert_eq!(extract(&pdf), "Top\nBottom");
}

#[test]
fn positional_order_sorts_top_to_bottom() {
    let pdf = single_page("BT /F1 12 Tf 72 700 Td (Bottom) Tj ET BT /F1 12 Tf 72 720 Td (Top) Tj ET");
    assert_eq!(extract(&pdf), "Top\nBottom");
}

#[test]
fn content_stream_order_keeps_drawing_order() {
    let pdf = single_page("BT /F1 12 Tf 72 700 Td (Bottom) Tj ET BT /F1 12 Tf 72 720 Td (Top) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let options = TextOptions::default().with_reading_order(ReadingOrder::ContentStream);
    let text = TextExtractor::with_options(&doc, options).page_text(0).unwrap();
    assert_eq!(text, "Bottom\nTop");
}

#[test]
fn same_line_drawn_right_to_left_is_reordered() {
    let pdf = single_page("BT /F1 12 Tf 200 720 Td (right) Tj ET BT /F1 12 Tf 72 720 Td (left) Tj ET");
    assert_eq!(extract(&pdf), "left right");
}

#[test]
fn superscript_stays_on_its_line() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (E = mc) Tj 4 Ts /F1 8 Tf (2) Tj ET");
    assert_eq!(extract(&pdf), "E = mc2");
}

#[test]
fn cm_transforms_are_applied() {
    // Scale by 2 around the text: still one line, still one word each.
    let pdf =
        single_page("q 2 0 0 2 0 0 cm BT /F1 6 Tf 36 360 Td (Scaled) Tj ET Q BT /F1 12 Tf 72 700 Td (Normal) Tj ET");
    assert_eq!(extract(&pdf), "Scaled\nNormal");
}

#[test]
fn rotated_text_is_kept_together() {
    let pdf = single_page("BT /F1 12 Tf 0 1 -1 0 100 100 Tm (Vertical) Tj ET");
    assert_eq!(extract(&pdf), "Vertical");
}

#[test]
fn fake_bold_duplicates_are_removed() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Bold) Tj ET BT /F1 12 Tf 72.4 720 Td (Bold) Tj ET");
    assert_eq!(extract(&pdf), "Bold");
}

#[test]
fn invisible_text_option() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td (Visible) Tj 3 Tr 0 -14 Td (Hidden) Tj ET");
    assert_eq!(extract(&pdf), "Visible\nHidden");
    let doc = Document::parse(&pdf).unwrap();
    let options = TextOptions::default().with_invisible_text(false);
    assert_eq!(
        TextExtractor::with_options(&doc, options).page_text(0).unwrap(),
        "Visible"
    );
}

// ------------------------------------------------------------------- fonts

#[test]
fn win_ansi_encoding() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
    let pdf = page_with_font(font, b"BT /F1 12 Tf 72 720 Td (caf\xe9 \x80 \x93quoted\x94) Tj ET");
    assert_eq!(extract(&pdf), "café € \u{201C}quoted\u{201D}");
}

#[test]
fn standard_encoding_is_the_type1_default() {
    let pdf = page_with_font(HELVETICA, b"BT /F1 12 Tf 72 720 Td (it\x27s \xae) Tj ET");
    assert_eq!(extract(&pdf), "it\u{2019}s \u{FB01}");
}

#[test]
fn differences_array() {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [65 /eacute /uni00F1 90 /f_i] >> >>";
    let pdf = page_with_font(font, b"BT /F1 12 Tf 72 720 Td (ABZC) Tj ET");
    assert_eq!(extract(&pdf), "éñfiC");
}

#[test]
fn explicit_widths_drive_spacing() {
    // Narrow declared widths (100) mean glyphs end early: the next run,
    // placed 30pt later, is a separate word.
    let font = "<< /Type /Font /Subtype /TrueType /BaseFont /Custom /FirstChar 65 /LastChar 66 /Widths [100 100] >>";
    let pdf = page_with_font(font, b"BT /F1 10 Tf 72 720 Td (AB) Tj 30 0 Td (BA) Tj ET");
    assert_eq!(extract(&pdf), "AB BA");
}

const TO_UNICODE_CMAP: &str = "/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
3 beginbfchar
<0001> <0048>
<0002> <0069>
<0020> <00660069>
endbfchar
2 beginbfrange
<0010> <0012> <0041>
<0030> <0031> [<0058> <0059>]
endbfrange
endcmap
CMapName currentdict /CMap defineresource pop
end
end";

fn type0_page(content: &[u8]) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let cmap = b.add_flate_stream("", TO_UNICODE_CMAP.as_bytes());
    let descendant = b.add(
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Custom /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 1000 /W [1 [600 300] 16 18 500] >>",
    );
    let font = b.add(&format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Custom /Encoding /Identity-H /DescendantFonts [{descendant} 0 R] /ToUnicode {cmap} 0 R >>"
    ));
    let content = b.add_stream("", content);
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    b.build()
}

#[test]
fn type0_identity_h_with_to_unicode() {
    let pdf = type0_page(b"BT /F1 12 Tf 72 720 Td <00010002> Tj ET");
    assert_eq!(extract(&pdf), "Hi");
}

#[test]
fn to_unicode_ranges_arrays_and_ligatures() {
    let pdf = type0_page(b"BT /F1 12 Tf 72 720 Td <001000110012> Tj 0 -14 Td <00300031> Tj 0 -14 Td <0020> Tj ET");
    assert_eq!(extract(&pdf), "ABC\nXY\nfi");
}

#[test]
fn cid_widths_affect_positions() {
    let pdf = type0_page(b"BT /F1 10 Tf 72 720 Td <00010002> Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let spans = TextExtractor::new(&doc).page_spans(0).unwrap();
    assert_eq!(spans.len(), 1);
    // CID 1 is 600 wide, CID 2 is 300: 0.9 em at 10pt = 9pt.
    let width = spans[0].bbox.width();
    assert!((width - 9.0).abs() < 1e-6, "width {width}");
}

#[test]
fn unicode_cmap_encoding_without_to_unicode() {
    let font = "<< /Type /Font /Subtype /Type0 /BaseFont /Custom /Encoding /UniGB-UCS2-H /DescendantFonts [<< /Type /Font /Subtype /CIDFontType0 /BaseFont /Custom >>] >>";
    let pdf = page_with_font(font, b"BT /F1 12 Tf 72 720 Td <4E2D6587> Tj ET");
    assert_eq!(extract(&pdf), "中文");
}

#[test]
fn missing_font_resource_falls_back() {
    let pdf = single_page("BT /Missing 12 Tf 72 720 Td (Still here) Tj ET");
    assert_eq!(extract(&pdf), "Still here");
}

#[test]
fn type3_font_matrix_scales_widths() {
    let font = "<< /Type /Font /Subtype /Type3 /FontMatrix [0.01 0 0 0.01 0 0] /FontBBox [0 0 100 100] /FirstChar 65 /LastChar 66 /Widths [50 50] /Encoding << /Differences [65 /A /B] >> /CharProcs << >> >>";
    let pdf = page_with_font(font, b"BT /F1 10 Tf 72 720 Td (AB) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let spans = TextExtractor::new(&doc).page_spans(0).unwrap();
    assert_eq!(spans[0].text, "AB");
    // Each glyph: 50 * 0.01 = 0.5 em -> 5pt at size 10.
    assert!((spans[0].bbox.width() - 10.0).abs() < 1e-6);
}

// ------------------------------------------------------- content structure

#[test]
fn compressed_content_stream() {
    let mut b = text_document(&[]);
    let catalog = 1;
    let tree = 2;
    let font = 3;
    let content = b.add_flate_stream("", b"BT /F1 12 Tf 72 720 Td (Deflated) Tj ET");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    assert_eq!(extract(&b.build()), "Deflated");
}

#[test]
fn content_array_is_concatenated() {
    let mut b = text_document(&[]);
    let (tree, font) = (2, 3);
    let c1 = b.add_stream("", b"BT /F1 12 Tf 72 720 Td");
    let c2 = b.add_flate_stream("", b"(Split) Tj ET");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents [{c1} 0 R {c2} 0 R] >>"
    ));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    assert_eq!(extract(&b.build()), "Split");
}

#[test]
fn form_xobjects_are_followed() {
    let mut b = text_document(&[]);
    let (tree, font) = (2, 3);
    let form = b.add_stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Matrix [1 0 0 1 0 -20] /Resources << /Font << /F1 {font} 0 R >> >>"),
        b"BT /F1 12 Tf 72 720 Td (In form) Tj ET",
    );
    let content = b.add_stream("", b"BT /F1 12 Tf 72 720 Td (Page) Tj ET q /X1 Do Q");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> /XObject << /X1 {form} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    assert_eq!(extract(&b.build()), "Page\nIn form");
}

#[test]
fn recursive_form_xobject_terminates() {
    let mut b = text_document(&[]);
    let (tree, font) = (2, 3);
    let form = b.reserve();
    b.set_stream(
        form,
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Resources << /Font << /F1 {font} 0 R >> /XObject << /Self {form} 0 R >> >>"),
        b"BT /F1 12 Tf 72 720 Td (Loop) Tj ET /Self Do",
    );
    let content = b.add_stream("", b"/Self Do");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /XObject << /Self {form} 0 R >> >> /Contents {content} 0 R >>"
    ));
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    assert_eq!(extract(&b.build()), "Loop");
}

#[test]
fn inline_images_do_not_disturb_text() {
    let mut content = b"BT /F1 12 Tf 72 720 Td (Before) Tj ET\nBI /W 4 /H 1 /BPC 8 /CS /G ID ".to_vec();
    content.extend_from_slice(b"\x00EI\xff");
    content.extend_from_slice(b" EI\nBT /F1 12 Tf 72 700 Td (After) Tj ET");
    let pdf = page_with_font(HELVETICA, &content);
    assert_eq!(extract(&pdf), "Before\nAfter");
}

/// Design rule: text extraction reads only the page content (and the form
/// XObjects it draws). Form fields (AcroForm widgets) and other annotations
/// are never inspected, even when they have appearance streams with text.
#[test]
fn form_fields_and_annotations_are_never_extracted() {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(HELVETICA);
    let resources = format!("<< /Font << /F1 {font} 0 R >> >>");
    let field_ap = b.add_stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 200 20] /Resources {resources}"),
        b"/Tx BMC BT /F1 10 Tf 2 5 Td (FIELD VALUE) Tj ET EMC",
    );
    let note_ap = b.add_stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 200 20] /Resources {resources}"),
        b"BT /F1 10 Tf 2 5 Td (FREETEXT NOTE) Tj ET",
    );
    let field = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (FIELD VALUE) /Rect [72 600 272 620] /AP << /N {field_ap} 0 R >> >>"
    ));
    let note = b.add(&format!(
        "<< /Type /Annot /Subtype /FreeText /Contents (FREETEXT NOTE) /Rect [72 500 272 520] /AP << /N {note_ap} 0 R >> >>"
    ));
    let content = b.add_stream("", b"BT /F1 12 Tf 72 720 Td (Page text only) Tj ET");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources {resources} /Contents {content} 0 R /Annots [{field} 0 R {note} 0 R] >>"
    ));
    b.set(
        catalog,
        &format!("<< /Type /Catalog /Pages {tree} 0 R /AcroForm << /Fields [{field} 0 R] /NeedAppearances false >> >>"),
    );
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);

    let pdf = b.build();
    assert_eq!(extract(&pdf), "Page text only");
    let doc = Document::parse(&pdf).unwrap();
    let spans = TextExtractor::new(&doc).page_spans(0).unwrap();
    assert!(
        spans
            .iter()
            .all(|s| !s.text.contains("FIELD") && !s.text.contains("NOTE"))
    );
}

#[test]
fn multiple_pages_are_separated_by_form_feed() {
    let pdf = text_document(&[
        "BT /F1 12 Tf 72 720 Td (First) Tj ET",
        "",
        "BT /F1 12 Tf 72 720 Td (Third) Tj ET",
    ])
    .build();
    assert_eq!(extract(&pdf), "First\x0C\x0CThird");
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.extract_page_text(2).unwrap(), "Third");
}

#[test]
fn malformed_operators_are_skipped() {
    let pdf = single_page("BT /F1 12 Tf 72 720 Td Tj (no operands above) Tj [unclosed Tf ET ) >> (tail) Tj");
    let text = extract(&pdf);
    assert!(text.contains("no operands above"), "{text}");
}

#[test]
fn spans_report_positions() {
    let pdf = single_page("BT /F1 10 Tf 100 500 Td (Hi) Tj ET");
    let doc = Document::parse(&pdf).unwrap();
    let spans = TextExtractor::new(&doc).page_spans(0).unwrap();
    assert_eq!(spans.len(), 1);
    let s = &spans[0];
    assert_eq!(s.text, "Hi");
    assert_eq!(s.font_name, "Helvetica");
    assert_eq!(s.font_size, 10.0);
    assert_eq!(s.angle, 0.0);
    // Helvetica: H = 722, i = 222 -> 9.44pt wide.
    assert!((s.bbox.x0 - 100.0).abs() < 1e-9);
    assert!((s.bbox.x1 - 109.44).abs() < 1e-9);
    assert!((s.bbox.y0 - 498.0).abs() < 1e-9);
    assert!((s.bbox.y1 - 508.0).abs() < 1e-9);
}
