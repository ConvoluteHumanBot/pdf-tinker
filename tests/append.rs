//! Appending pages at the end of a document (`pdfrs::append`), as a new
//! revision.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::*;
use pdfrs::append::{self, Annotations, AppendOptions, Source};
use pdfrs::sign::{self, Coverage, DocMdpPermissions, SignOptions, SignedData};
use pdfrs::{Document, Error, ObjId, Object, Rect};

const A4: (f64, f64) = (595.276, 841.89);

fn two_pages() -> PdfBuilder {
    text_document(&[
        "BT /F1 12 Tf 72 720 Td (First page) Tj ET",
        "BT /F1 12 Tf 72 720 Td (Second page) Tj ET",
    ])
}

fn blank_a4<'s, 'b>() -> Source<'s, 'b> {
    Source::blank(A4.0, A4.1)
}

fn append_to(pdf: &[u8], sources: &[Source<'_, '_>]) -> pdfrs::Result<Vec<u8>> {
    let doc = Document::parse(pdf).unwrap();
    append::append(&doc, sources, &AppendOptions::default())
}

fn page_texts(pdf: &[u8]) -> Vec<String> {
    let doc = Document::parse(pdf).unwrap();
    let mut extractor = pdfrs::text::TextExtractor::new(&doc);
    (0..doc.page_count().unwrap())
        .map(|i| extractor.page_text(i).unwrap())
        .collect()
}

/// Checks what every append must keep: the original bytes as a prefix, a
/// document that parses without repair, the existing pages' text, and
/// `added` new pages after them.
fn check_appended(original: &[u8], updated: &[u8], added: usize) {
    assert!(updated.starts_with(original), "original bytes untouched");
    let doc = Document::parse(updated).unwrap();
    assert!(!doc.is_repaired(), "no repair needed");
    let before = page_texts(original);
    let after = page_texts(updated);
    assert_eq!(after.len(), before.len() + added);
    assert_eq!(after[..before.len()], before[..], "existing pages unchanged");
}

#[test]
fn blank_pages_on_classic_and_compressed_documents() {
    for compressed in [false, true] {
        let builder = two_pages();
        let base = if compressed {
            builder.build_compressed()
        } else {
            builder.build()
        };
        let sources = [blank_a4(), Source::blank(300.0, 200.5)];
        let updated = append_to(&base, &sources).unwrap();
        check_appended(&base, &updated, 2);

        let revision = &updated[base.len()..];
        // The new cross-reference section is of the newest one's kind.
        assert_eq!(find_bytes(revision, b"/Type /XRef").is_some(), compressed);
        assert_eq!(find_bytes(revision, b"\nxref\n").is_some(), !compressed);

        let doc = Document::parse(&updated).unwrap();
        let third = doc.page(2).unwrap();
        assert_eq!(third.media_box(), Rect::new(0.0, 0.0, A4.0, A4.1));
        assert_eq!(third.rotation(), 0);
        assert!(third.dict().get("Contents").is_none());
        assert!(third.resources().is_some_and(|r| r.is_empty()));
        assert_eq!(doc.page(3).unwrap().media_box(), Rect::new(0.0, 0.0, 300.0, 200.5));
        assert!(page_texts(&updated)[2..].iter().all(String::is_empty));

        // Only the root of the page tree (object 2) and the new pages.
        let appended =
            append::append_appended(&Document::parse(&base).unwrap(), &sources, &AppendOptions::default()).unwrap();
        assert_eq!(appended, revision, "append_appended is the revision alone");
        let next = 8; // catalog, tree, font, 2 × (content, page)
        let written: Vec<u32> = (1..next + 4).filter(|&n| rewrites(revision, n)).collect();
        let expected = match compressed {
            false => vec![2, next, next + 1],
            // The object and xref streams of the original take 8 and 9.
            true => vec![2, next + 2, next + 3],
        };
        assert_eq!(written, expected);
        let root = doc.resolve_dict(&Object::Reference(ObjId::new(2, 0))).unwrap();
        assert_eq!(root.get_i64("Count"), Some(4));
        let kids = root.get("Kids").and_then(Object::as_array).unwrap();
        assert_eq!(kids.len(), 4);
        let page = doc.resolve_dict(&kids[3]).unwrap();
        assert_eq!(page.get("Parent"), Some(&Object::Reference(ObjId::new(2, 0))));
    }
}

#[test]
fn appending_again_chains_revisions() {
    let base = two_pages().build();
    let once = append_to(&base, &[blank_a4()]).unwrap();
    let twice = append_to(&once, &[Source::blank(100.0, 100.0)]).unwrap();
    check_appended(&once, &twice, 1);
    let doc = Document::parse(&twice).unwrap();
    assert_eq!(doc.page_count().unwrap(), 4);
    assert_eq!(doc.page(3).unwrap().media_box(), Rect::new(0.0, 0.0, 100.0, 100.0));
}

#[test]
fn many_pages_go_below_one_new_node() {
    for compressed in [false, true] {
        let builder = two_pages();
        let base = if compressed {
            builder.build_compressed()
        } else {
            builder.build()
        };
        let sources: Vec<Source> = (1..=20).map(|i| Source::blank(100.0 + f64::from(i), 100.0)).collect();
        let updated = append_to(&base, &sources).unwrap();
        check_appended(&base, &updated, 20);
        let doc = Document::parse(&updated).unwrap();
        for i in 0..20 {
            let width = doc.page(2 + i).unwrap().media_box().width();
            assert_eq!(width, 101.0 + i as f64, "pages in order");
        }
        let root = doc.resolve_dict(&Object::Reference(ObjId::new(2, 0))).unwrap();
        assert_eq!(root.get_i64("Count"), Some(22));
        let kids = root.get("Kids").and_then(Object::as_array).unwrap();
        assert_eq!(kids.len(), 3, "two pages and the new node");
        let node = doc.resolve_dict(&kids[2]).unwrap();
        assert_eq!(node.type_name(), Some(&b"Pages"[..]));
        assert_eq!(node.get_i64("Count"), Some(20));
        assert_eq!(node.get("Parent"), Some(&Object::Reference(ObjId::new(2, 0))));
        let first = node.get("Kids").and_then(Object::as_array).unwrap()[0].clone();
        assert_eq!(doc.resolve_dict(&first).unwrap().get("Parent"), Some(&kids[2]));
    }
}

#[test]
fn indirect_kids_and_count_are_rewritten_in_place() {
    let mut b = two_pages();
    let kids = b.add("[5 0 R 7 0 R]");
    let count = b.add("2");
    b.set(2, &format!("<< /Type /Pages /Kids {kids} 0 R /Count {count} 0 R >>"));
    let base = b.build();
    let updated = append_to(&base, &[blank_a4()]).unwrap();
    check_appended(&base, &updated, 1);
    let revision = &updated[base.len()..];
    assert!(!rewrites(revision, 2), "the root keeps referring to both");
    assert!(rewrites(revision, kids) && rewrites(revision, count));
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(doc.resolve(ObjId::new(count, 0)).unwrap(), Object::Integer(3));
    let array = doc.resolve(ObjId::new(kids, 0)).unwrap();
    assert_eq!(array.as_array().map(<[_]>::len), Some(3));
}

#[test]
fn new_pages_do_not_inherit_the_roots_attributes() {
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Rotated) Tj ET"]);
    // Page 5 inherits everything from the root.
    b.set(5, "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>");
    b.set(
        2,
        "<< /Type /Pages /Kids [5 0 R] /Count 1 /Rotate 90 /MediaBox [0 0 500 500] \
         /CropBox [10 10 490 490] /Resources << /Font << /F1 3 0 R >> >> >>",
    );
    let base = b.build();
    let updated = append_to(&base, &[Source::blank(200.0, 100.0)]).unwrap();
    check_appended(&base, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    let old = doc.page(0).unwrap();
    assert_eq!(
        (old.rotation(), old.crop_box()),
        (90, Rect::new(10.0, 10.0, 490.0, 490.0))
    );
    let new = doc.page(1).unwrap();
    assert_eq!(new.rotation(), 0);
    assert_eq!(new.media_box(), Rect::new(0.0, 0.0, 200.0, 100.0));
    assert_eq!(new.crop_box(), new.media_box());
    assert!(new.resources().is_some_and(|r| r.get("Font").is_none()));
    assert_eq!(new.dict().get_i64("Rotate"), Some(0));

    // Without them on the root, the new page sets neither.
    let plain = append_to(&two_pages().build(), &[blank_a4()]).unwrap();
    let doc = Document::parse(&plain).unwrap();
    let page = doc.page(2).unwrap();
    assert!(!page.dict().contains_key("Rotate") && !page.dict().contains_key("CropBox"));
}

#[test]
fn a_direct_page_tree_root_becomes_indirect() {
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Only page) Tj ET"]);
    b.set(
        1,
        "<< /Type /Catalog /Pages << /Type /Pages /Kids [5 0 R] /Count 1 >> >>",
    );
    let base = b.build();
    let updated = append_to(&base, &[blank_a4()]).unwrap();
    check_appended(&base, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    let root = doc
        .catalog()
        .unwrap()
        .get("Pages")
        .and_then(Object::as_reference)
        .unwrap();
    let page = doc.page(1).unwrap();
    assert_eq!(page.dict().get("Parent"), Some(&Object::Reference(root)));
    assert_eq!(
        doc.resolve_dict(&Object::Reference(root)).unwrap().get_i64("Count"),
        Some(2)
    );
}

#[test]
fn a_wrong_count_is_corrected() {
    let mut b = two_pages();
    b.set(2, "<< /Type /Pages /Kids [5 0 R 7 0 R] /Count (two) >>");
    let base = b.build();
    let updated = append_to(&base, &[blank_a4()]).unwrap();
    let doc = Document::parse(&updated).unwrap();
    let root = doc.resolve_dict(&Object::Reference(ObjId::new(2, 0))).unwrap();
    assert_eq!(root.get_i64("Count"), Some(3));
}

#[test]
fn an_empty_document_gets_its_first_page() {
    let mut b = PdfBuilder::new();
    let catalog = b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [] /Count 0 >>");
    b.root(catalog);
    let base = b.build();
    let updated = append_to(&base, &[blank_a4()]).unwrap();
    check_appended(&base, &updated, 1);
}

#[test]
fn refusals() {
    let base = two_pages().build();
    let err = append_to(&base, &[]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
    for (w, h) in [
        (0.0, 100.0),
        (100.0, -5.0),
        (2.9, 100.0),
        (14_400.1, 100.0),
        (f64::NAN, 100.0),
        (100.0, f64::INFINITY),
    ] {
        let err = append_to(&base, &[blank_a4(), Source::blank(w, h)]).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)), "{w} × {h}: {err:?}");
    }
    append_to(&base, &[Source::blank(3.0, 14_400.0)]).unwrap();

    // A repaired document has no revision chain to append to.
    let mut damaged = base.clone();
    let at = rfind_bytes(&damaged, b"startxref").unwrap();
    damaged.truncate(at);
    damaged.extend_from_slice(b"startxref\n999999\n%%EOF\n");
    let doc = Document::parse(&damaged).unwrap();
    assert!(doc.is_repaired());
    let err = append::append(&doc, &[blank_a4()], &AppendOptions::default()).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");

    // The root of the page tree is a page.
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Leaf) Tj ET"]);
    b.set(1, "<< /Type /Catalog /Pages 5 0 R >>");
    let err = append_to(&b.build(), &[blank_a4()]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
}

/// Writes sample results to the folder named by `PDFRS_APPEND_OUT`, for
/// external tools (pypdf strict, MuPDF). Does nothing without it.
#[test]
fn write_samples() {
    let Some(dir) = std::env::var_os("PDFRS_APPEND_OUT") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let many: Vec<Source> = (0..20).map(|_| blank_a4()).collect();
    let mut rotated = text_document(&["BT /F1 12 Tf 72 720 Td (Rotated) Tj ET"]);
    rotated.set(5, "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>");
    rotated.set(
        2,
        "<< /Type /Pages /Kids [5 0 R] /Count 1 /Rotate 90 /MediaBox [0 0 500 500] \
         /CropBox [10 10 490 490] /Resources << /Font << /F1 3 0 R >> >> >>",
    );
    let samples = [
        ("blank_classic", two_pages().build(), vec![blank_a4()]),
        ("blank_compressed", two_pages().build_compressed(), vec![blank_a4()]),
        ("blank_many", two_pages().build_compressed(), many),
        ("blank_inherited", rotated.build(), vec![Source::blank(200.0, 100.0)]),
    ];
    for (name, base, sources) in samples {
        let updated = append_to(&base, &sources).unwrap();
        std::fs::write(dir.join(format!("{name}.pdf")), updated).unwrap();
    }

    // Imported pages: `<name>_<mode>.pdf` holds the target's pages followed
    // by the source's; `<name>_source.pdf` is the source, for comparison.
    let modes = [
        ("keep", Annotations::Keep),
        ("flatten", Annotations::Flatten),
        ("remove", Annotations::Remove),
    ];
    let mut imports = vec![
        ("inheriting".to_owned(), inheriting_source().build()),
        ("annotated".to_owned(), annotated_source().build()),
        ("layered".to_owned(), layered_source()),
    ];
    // The corpus (private documents included), by number only.
    let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("corpus");
    let mut paths: Vec<std::path::PathBuf> = [corpus.clone(), corpus.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
        .collect();
    paths.sort();
    imports.extend(
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("corpus{i:02}"), std::fs::read(p).unwrap())),
    );
    // Images: every file of the folder named by `PDFRS_APPEND_IMAGES` after
    // two pages, with the default maximum resolution (`_72`) and whole
    // (`_full`), plus one as a figure in a tagged document.
    if let Some(images) = std::env::var_os("PDFRS_APPEND_IMAGES") {
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(images)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| ["jpg", "jpeg", "png"].iter().any(|x| e.eq_ignore_ascii_case(x)))
            })
            .collect();
        files.sort();
        let base = two_pages().build();
        for path in &files {
            let stem = path.file_stem().unwrap().to_string_lossy();
            let data = std::fs::read(path).unwrap();
            for (suffix, dpi) in [("72", Some(72)), ("full", None)] {
                let options = AppendOptions::default().with_max_image_dpi(dpi);
                match append_images(&base, &[Source::image(&data)], &options) {
                    Ok(updated) => std::fs::write(dir.join(format!("image_{stem}_{suffix}.pdf")), updated).unwrap(),
                    Err(e) => eprintln!("image {stem} ({suffix}): {e}"),
                }
            }
        }
        if let Some(path) = files.first() {
            let data = std::fs::read(path).unwrap();
            let sources = [
                Source::image(&data),
                Source::image(&data).with_alt_text("A test picture"),
            ];
            let updated = append_to(&tagged_form(true), &sources).unwrap();
            std::fs::write(dir.join("image_tagged.pdf"), updated).unwrap();
        }
    }

    let target = two_pages().build();
    for (name, source_bytes) in &imports {
        let Ok(source) = Document::parse(source_bytes) else {
            continue;
        };
        if source.is_repaired() {
            continue;
        }
        std::fs::write(dir.join(format!("{name}_source.pdf")), source_bytes).unwrap();
        for (mode_name, mode) in modes {
            if let Ok(updated) = append_with(&target, &[Source::document(&source)], mode) {
                std::fs::write(dir.join(format!("{name}_{mode_name}.pdf")), updated).unwrap();
            }
        }
    }
}

/// FNV-1a over the signed bytes: a deterministic stand-in for a signer.
fn fake_signature(data: &SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in data.parts() {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    Ok(h.to_be_bytes().repeat(4))
}

fn sign_options() -> SignOptions {
    SignOptions::default()
        .with_reserved_size(1024)
        .with_signing_time(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
}

#[test]
fn signed_documents() {
    let base = two_pages().build();

    // After approval signatures, pages can be added; each signature keeps
    // covering the revision it signed.
    let approved = sign::sign(&Document::parse(&base).unwrap(), &sign_options(), &fake_signature).unwrap();
    let updated = append_to(&approved, &[blank_a4()]).unwrap();
    check_appended(&approved, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    let signatures = doc.signatures().unwrap();
    assert_eq!(signatures.len(), 1);
    assert_eq!(signatures[0].coverage, Coverage::Revision { end: approved.len() });

    // No certification level allows adding pages.
    for p in [
        DocMdpPermissions::NoChanges,
        DocMdpPermissions::FillFormsAndSign,
        DocMdpPermissions::FillFormsSignAndAnnotate,
    ] {
        let options = sign_options().with_certification(p);
        let certified = sign::sign(&Document::parse(&base).unwrap(), &options, &fake_signature).unwrap();
        let err = append_to(&certified, &[blank_a4()]).unwrap_err();
        assert!(matches!(err, Error::NotPermitted(_)), "{p:?}: {err:?}");
    }
}

// ------------------------------------------------------ pages of other PDFs

fn build(b: &PdfBuilder, compressed: bool) -> Vec<u8> {
    if compressed { b.build_compressed() } else { b.build() }
}

fn append_with(pdf: &[u8], sources: &[Source<'_, '_>], annotations: Annotations) -> pdfrs::Result<Vec<u8>> {
    let doc = Document::parse(pdf).unwrap();
    append::append(&doc, sources, &AppendOptions::default().with_annotations(annotations))
}

/// Three pages whose font, resources, media box and rotation are inherited
/// from the page tree's root; the second overrides the rotation and has a
/// crop box, the third has its own media box. An outline and page labels
/// that must not be copied.
fn inheriting_source() -> PdfBuilder {
    let mut b = PdfBuilder::new();
    b.set(
        1,
        "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /PageLabels << /Nums [0 << /S /r >>] >> >>",
    );
    b.set(
        2,
        "<< /Type /Pages /Kids [5 0 R 7 0 R 9 0 R] /Count 3 /Resources << /Font << /F1 3 0 R >> >> \
         /MediaBox [0 0 400 600] /Rotate 90 >>",
    );
    b.set(3, HELVETICA);
    let page = |content: u32, extra: &str| format!("<< /Type /Page /Parent 2 0 R /Contents {content} 0 R {extra} >>");
    b.set_stream(4, "", b"BT /F1 12 Tf 72 500 Td (Source one) Tj ET");
    b.set(5, &page(4, ""));
    b.set_stream(6, "", b"BT /F1 12 Tf 72 500 Td (Source two) Tj ET");
    b.set(7, &page(6, "/Rotate 0 /CropBox [10 10 390 590]"));
    b.set_stream(8, "", b"BT /F1 12 Tf 72 100 Td (Source three) Tj ET");
    b.set(9, &page(8, "/MediaBox [0 0 200 200]"));
    b.set(10, "<< /Type /Outlines /First 11 0 R /Last 11 0 R /Count 1 >>");
    b.set(11, "<< /Title (Outline entry) /Parent 10 0 R /Dest [7 0 R /Fit] >>");
    b.root(1);
    b
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn pages_of_another_document() {
    for (target_compressed, source_compressed) in [(false, false), (false, true), (true, false), (true, true)] {
        let base = build(&two_pages(), target_compressed);
        let source_bytes = build(&inheriting_source(), source_compressed);
        let source = Document::parse(&source_bytes).unwrap();
        let updated = append_to(&base, &[Source::document(&source)]).unwrap();
        check_appended(&base, &updated, 3);
        let texts = page_texts(&updated);
        assert_eq!(
            texts[2..],
            page_texts(&source_bytes)[..],
            "imported pages extract like their source"
        );

        let doc = Document::parse(&updated).unwrap();
        let (one, two, three) = (doc.page(2).unwrap(), doc.page(3).unwrap(), doc.page(4).unwrap());
        assert_eq!(
            (one.media_box(), one.rotation()),
            (Rect::new(0.0, 0.0, 400.0, 600.0), 90)
        );
        assert_eq!(one.crop_box(), one.media_box());
        assert_eq!(two.rotation(), 0);
        assert_eq!(two.crop_box(), Rect::new(10.0, 10.0, 390.0, 590.0));
        assert_eq!(
            (three.media_box(), three.rotation()),
            (Rect::new(0.0, 0.0, 200.0, 200.0), 90)
        );
        for page in [&one, &two, &three] {
            // Inherited attributes are written on the page itself.
            for k in ["MediaBox", "Resources"] {
                assert!(page.dict().contains_key(k), "{k}");
            }
            assert!(
                page.dict()
                    .get("Parent")
                    .is_some_and(|p| *p == Object::Reference(ObjId::new(2, 0)))
            );
        }

        let revision = &updated[base.len()..];
        assert_eq!(
            count(revision, b"/BaseFont /Helvetica"),
            1,
            "the shared font is copied once"
        );
        assert_eq!(count(revision, b"/Type /Pages"), 1, "only the target's root");
        assert_eq!(count(revision, b"/Type /Catalog"), 0, "the catalog is unchanged");
        assert_eq!(count(revision, b"Outline entry"), 0, "outlines are not copied");
        assert_eq!(count(revision, b"/PageLabels"), 0);
    }
}

#[test]
fn chosen_pages_in_the_order_given() {
    let base = two_pages().build();
    let source_bytes = inheriting_source().build();
    let source = Document::parse(&source_bytes).unwrap();
    let updated = append_to(&base, &[Source::pages(&source, [2, 0])]).unwrap();
    check_appended(&base, &updated, 2);
    let source_texts = page_texts(&source_bytes);
    let texts = page_texts(&updated);
    assert_eq!((&texts[2], &texts[3]), (&source_texts[2], &source_texts[0]));
    let revision = &updated[base.len()..];
    assert!(
        find_bytes(revision, b"Source two").is_none(),
        "page two's content is not copied"
    );

    // Several sources, of several kinds, in one revision.
    let other_bytes = single_page("BT /F1 12 Tf 72 720 Td (Other) Tj ET");
    let other = Document::parse(&other_bytes).unwrap();
    let sources = [
        Source::pages(&source, [1]),
        blank_a4(),
        Source::document(&other),
        Source::pages(&source, [1]),
    ];
    let updated = append_to(&base, &sources).unwrap();
    check_appended(&base, &updated, 4);
    let texts = page_texts(&updated);
    assert_eq!(texts[2], source_texts[1]);
    assert_eq!(texts[3], "");
    assert_eq!(texts[4], page_texts(&other_bytes)[0]);
    assert_eq!(texts[5], source_texts[1], "the same page again, from another source");
}

#[test]
fn a_document_appended_to_itself() {
    for compressed in [false, true] {
        let base = build(&two_pages(), compressed);
        let doc = Document::parse(&base).unwrap();
        let updated = append::append(&doc, &[Source::document(&doc)], &AppendOptions::default()).unwrap();
        check_appended(&base, &updated, 2);
        let texts = page_texts(&updated);
        assert_eq!(texts[2..], texts[..2]);
    }
}

#[test]
fn page_source_refusals() {
    let base = two_pages().build();
    let source_bytes = inheriting_source().build();
    let source = Document::parse(&source_bytes).unwrap();
    let err = append_to(&base, &[Source::pages(&source, [0, 3])]).unwrap_err();
    assert_eq!(err, Error::PageOutOfRange { index: 3, count: 3 });
    let err = append_to(&base, &[Source::pages(&source, [1, 1])]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
    let err = append_to(&base, &[Source::pages(&source, [])]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "nothing to append: {err:?}");

    // A damaged source.
    let mut damaged = source_bytes.clone();
    let at = rfind_bytes(&damaged, b"startxref").unwrap();
    damaged.truncate(at);
    damaged.extend_from_slice(b"startxref\n999999\n%%EOF\n");
    let damaged = Document::parse(&damaged).unwrap();
    let err = append_to(&base, &[Source::document(&damaged)]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
}

#[test]
fn many_imported_pages_go_below_one_new_node() {
    let base = two_pages().build();
    let pages: Vec<&str> = (0..20).map(|_| "BT /F1 12 Tf 72 720 Td (Many) Tj ET").collect();
    let source_bytes = text_document(&pages).build_compressed();
    let source = Document::parse(&source_bytes).unwrap();
    let updated = append_to(&base, &[Source::document(&source)]).unwrap();
    check_appended(&base, &updated, 20);
    assert!(page_texts(&updated)[2..].iter().all(|t| t == "Many"));
}

/// Two pages with annotations of every kind (`annotations` in the tests
/// documents which survive):
///
/// - page one (5): links to page two (12: explicit destination, 13: named
///   by a string in the `/Names /Dests` tree, 14: named by a name in
///   `/Dests`), a URI link (15), a text note (16) with its popup (17), a
///   stamp showing "Stamped" (18) and a hidden one showing "Hidden" (19), a
///   text field `name` showing "Ada" (20, its appearance without
///   `/Subtype`), a signed signature field `sig` showing "Signed" (22), and
///   the widget of `group.a` (24);
/// - page two (7): the widget of `group.b` (25) and a link back to page one
///   (26, a go-to action).
fn annotated_source() -> PdfBuilder {
    let mut b = PdfBuilder::new();
    b.set(
        1,
        "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 27 0 R >> /Dests 28 0 R \
         /AcroForm << /Fields [20 0 R 22 0 R 23 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 3 0 R >> >> \
         /SigFlags 3 >> >>",
    );
    b.set(2, "<< /Type /Pages /Kids [5 0 R 7 0 R] /Count 2 >>");
    b.set(3, HELVETICA);
    b.set_stream(4, "", b"BT /F1 12 Tf 72 720 Td (Page one) Tj ET");
    let page = |content: u32, annots: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
             /Contents {content} 0 R /Annots [{annots}] >>"
        )
    };
    b.set(
        5,
        &page(
            4,
            "12 0 R 13 0 R 14 0 R 15 0 R 16 0 R 17 0 R 18 0 R 19 0 R 20 0 R 22 0 R 24 0 R",
        ),
    );
    b.set_stream(6, "", b"BT /F1 12 Tf 72 720 Td (Page two) Tj ET");
    b.set(7, &page(6, "25 0 R 26 0 R"));
    let ap = |subtype: &str, text: &str| {
        (
            format!("/Type /XObject {subtype} /BBox [0 0 100 20] /Resources << /Font << /Helv 3 0 R >> >>"),
            format!("BT /Helv 10 Tf 2 5 Td ({text}) Tj ET").into_bytes(),
        )
    };
    for (n, subtype, text) in [
        (8, "/Subtype /Form", "Stamped"),
        (9, "/Subtype /Form", "Hidden"),
        (10, "", "Ada"),
        (11, "/Subtype /Form", "Signed"),
    ] {
        let (dict, data) = ap(subtype, text);
        b.set_stream(n, &dict, &data);
    }
    b.set(
        12,
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /Dest [7 0 R /XYZ 0 792 0] >>",
    );
    b.set(
        13,
        "<< /Type /Annot /Subtype /Link /Rect [10 0 20 10] /A << /S /GoTo /D (second) >> >>",
    );
    b.set(14, "<< /Type /Annot /Subtype /Link /Rect [20 0 30 10] /Dest /chap >>");
    b.set(
        15,
        "<< /Type /Annot /Subtype /Link /Rect [30 0 40 10] /A << /S /URI /URI (https://example.com/) >> >>",
    );
    b.set(
        16,
        "<< /Type /Annot /Subtype /Text /Rect [20 20 40 40] /Contents (note) /Popup 17 0 R >>",
    );
    b.set(
        17,
        "<< /Type /Annot /Subtype /Popup /Rect [40 40 140 100] /Parent 16 0 R >>",
    );
    b.set(
        18,
        "<< /Type /Annot /Subtype /Stamp /Rect [100 100 200 120] /AP << /N 8 0 R >> /F 4 >>",
    );
    b.set(
        19,
        "<< /Type /Annot /Subtype /Stamp /Rect [100 200 200 220] /AP << /N 9 0 R >> /F 6 >>",
    );
    b.set(
        20,
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ada) /Rect [100 300 300 320] /P 5 0 R \
         /AP << /N 10 0 R >> /StructParent 3 >>",
    );
    b.set(
        21,
        "<< /Type /Sig /Filter /Adobe.PPKLite /ByteRange [0 1 2 3] /Contents <00> >>",
    );
    b.set(
        22,
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /V 21 0 R /Rect [100 400 200 440] /P 5 0 R \
         /AP << /N 11 0 R >> >>",
    );
    b.set(23, "<< /T (group) /FT /Tx /Kids [24 0 R 25 0 R] >>");
    b.set(
        24,
        "<< /Type /Annot /Subtype /Widget /T (a) /Parent 23 0 R /Rect [100 500 200 520] /P 5 0 R >>",
    );
    b.set(
        25,
        "<< /Type /Annot /Subtype /Widget /T (b) /Parent 23 0 R /Rect [100 500 200 520] /P 7 0 R >>",
    );
    b.set(
        26,
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /A << /S /GoTo /D [5 0 R /Fit] >> >>",
    );
    b.set(27, "<< /Names [(second) [7 0 R /Fit]] >>");
    b.set(28, "<< /chap << /D [7 0 R /FitH 500] >> >>");
    b.root(1);
    b
}

/// The annotation dictionaries of a page, with their references.
fn annotations_of<'a>(doc: &Document<'a>, page: usize) -> Vec<(Object<'a>, pdfrs::Dict<'a>)> {
    let page = doc.page(page).unwrap();
    let Some(annots) = page.dict().get("Annots") else {
        return Vec::new();
    };
    let Object::Array(items) = doc.deref(annots).unwrap() else {
        panic!("/Annots is an array")
    };
    items
        .into_iter()
        .map(|a| (a.clone(), doc.resolve_dict(&a).unwrap()))
        .collect()
}

fn find_annotation<'a>(annots: &[(Object<'a>, pdfrs::Dict<'a>)], rect: [i64; 4]) -> (Object<'a>, pdfrs::Dict<'a>) {
    annots
        .iter()
        .find(|(_, d)| {
            d.get("Rect")
                .and_then(Object::as_array)
                .is_some_and(|r| r.iter().map(|v| v.as_i64()).collect::<Vec<_>>() == rect.map(Some))
        })
        .cloned()
        .expect("annotation with this rectangle")
}

/// The target's top-level fields: (name, dictionary).
fn top_fields<'a>(doc: &Document<'a>) -> Vec<(String, pdfrs::Dict<'a>)> {
    let catalog = doc.catalog().unwrap();
    let Some(form) = catalog.get("AcroForm").map(|f| doc.resolve_dict(f).unwrap()) else {
        return Vec::new();
    };
    let Object::Array(fields) = doc.deref(form.get("Fields").unwrap()).unwrap() else {
        panic!("/Fields is an array")
    };
    fields
        .iter()
        .map(|f| {
            let dict = doc.resolve_dict(f).unwrap();
            let name = dict
                .get("T")
                .and_then(Object::as_string)
                .map(|t| String::from_utf8_lossy(t).into_owned());
            (name.unwrap_or_default(), dict)
        })
        .collect()
}

#[test]
fn kept_annotations_and_fields() {
    for compressed in [false, true] {
        let base = build(&two_pages(), compressed);
        let source_bytes = build(&annotated_source(), compressed);
        let source = Document::parse(&source_bytes).unwrap();
        let updated = append_with(&base, &[Source::document(&source)], Annotations::Keep).unwrap();
        check_appended(&base, &updated, 2);
        assert_eq!(page_texts(&updated)[2..], page_texts(&source_bytes)[..]);
        let doc = Document::parse(&updated).unwrap();
        let (one, two) = (doc.page(2).unwrap().id().unwrap(), doc.page(3).unwrap().id().unwrap());
        let first = annotations_of(&doc, 2);
        assert_eq!(first.len(), 11, "every annotation of page one");
        for (_, annot) in &first {
            assert_eq!(annot.get("P"), Some(&Object::Reference(one)));
            assert!(!annot.contains_key("StructParent"));
        }

        // Links lead to the imported page two; named destinations become
        // explicit ones.
        fn dest_page<'a>(doc: &Document<'a>, dest: &Object<'a>) -> Object<'a> {
            doc.deref(dest).unwrap().as_array().unwrap()[0].clone()
        }
        let dest_page = |dest: &Object<'_>| dest_page(&doc, &dest.clone().into_owned());
        let (_, explicit) = find_annotation(&first, [0, 0, 10, 10]);
        assert_eq!(dest_page(explicit.get("Dest").unwrap()), Object::Reference(two));
        let (_, by_string) = find_annotation(&first, [10, 0, 20, 10]);
        let action = doc.resolve_dict(by_string.get("A").unwrap()).unwrap();
        assert_eq!(dest_page(action.get("D").unwrap()), Object::Reference(two));
        let (_, by_name) = find_annotation(&first, [20, 0, 30, 10]);
        let dest = doc.deref(by_name.get("Dest").unwrap()).unwrap();
        assert_eq!(
            dest.as_array().unwrap()[1..],
            [
                pdfrs::Object::Name(pdfrs::Name::new(&b"FitH"[..])),
                Object::Integer(500)
            ]
        );
        let (_, back) = find_annotation(&annotations_of(&doc, 3), [0, 0, 10, 10]);
        let action = doc.resolve_dict(back.get("A").unwrap()).unwrap();
        assert_eq!(dest_page(action.get("D").unwrap()), Object::Reference(one));

        // The note and its popup still point at each other.
        let (note_ref, note) = find_annotation(&first, [20, 20, 40, 40]);
        let popup = doc.resolve_dict(note.get("Popup").unwrap()).unwrap();
        assert_eq!(popup.get("Parent"), Some(&note_ref));

        // Fields join the target's AcroForm, with the source's /DA and /DR.
        let fields = top_fields(&doc);
        let names: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["name", "sig", "group"]);
        let (name_ref, name_widget) = find_annotation(&first, [100, 300, 300, 320]);
        assert_eq!(
            name_widget.get("DA").and_then(Object::as_string),
            Some(&b"/Helv 0 Tf 0 g"[..])
        );
        let form = doc
            .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
            .unwrap();
        let acro_fields = doc.deref(form.get("Fields").unwrap()).unwrap();
        assert_eq!(acro_fields.as_array().unwrap()[0], name_ref);
        let dr = doc.resolve_dict(form.get("DR").unwrap()).unwrap();
        assert!(doc.resolve_dict(dr.get("Font").unwrap()).unwrap().contains_key("Helv"));
        assert_eq!(form.get_i64("SigFlags"), Some(1), "SignaturesExist, not AppendOnly");
        // The signature field is copied unsigned, without its appearance.
        let (_, sig) = find_annotation(&first, [100, 400, 200, 440]);
        assert!(!sig.contains_key("V") && !sig.contains_key("AP"));
        assert_eq!(count(&updated[base.len()..], b"/ByteRange"), 0);
        // Both widgets of `group` were imported.
        let group = &fields[2].1;
        assert_eq!(
            doc.deref(group.get("Kids").unwrap()).unwrap().as_array().unwrap().len(),
            2
        );
        #[cfg(feature = "form")]
        {
            let names: Vec<String> = doc.form_fields().unwrap().into_iter().map(|f| f.name).collect();
            assert_eq!(names, ["name", "sig", "group.a", "group.b"]);
        }
    }
}

#[test]
fn links_to_pages_not_imported_are_dropped() {
    let base = two_pages().build();
    let source_bytes = annotated_source().build();
    let source = Document::parse(&source_bytes).unwrap();
    let updated = append_with(&base, &[Source::pages(&source, [0])], Annotations::Keep).unwrap();
    check_appended(&base, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    let annots = annotations_of(&doc, 2);
    assert_eq!(annots.len(), 8, "the three links to page two are gone");
    find_annotation(&annots, [30, 0, 40, 10]); // The URI link stays.
    let fields = top_fields(&doc);
    let group = &fields.iter().find(|(n, _)| n == "group").unwrap().1;
    let kids = doc.deref(group.get("Kids").unwrap()).unwrap();
    assert_eq!(kids.as_array().unwrap().len(), 1, "only the imported widget");
    let revision = &updated[base.len()..];
    assert!(
        find_bytes(revision, b"/T (b)").is_none(),
        "page two's widget is not copied"
    );
    assert!(find_bytes(revision, b"Page two").is_none());
}

#[test]
fn fields_named_like_existing_ones_are_renamed() {
    let base = annotated_source().build();
    let doc = Document::parse(&base).unwrap();
    let sources = [Source::document(&doc), Source::pages(&doc, [0])];
    let updated = append::append(&doc, &sources, &AppendOptions::default()).unwrap();
    check_appended(&base, &updated, 3);
    let doc = Document::parse(&updated).unwrap();
    let names: Vec<String> = top_fields(&doc).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "name", "sig", "group", "name_2", "sig_2", "group_2", "name_3", "sig_3", "group_3"
        ]
    );
    #[cfg(feature = "form")]
    {
        let fields = doc.form_fields().unwrap();
        assert!(fields.iter().any(|f| f.name == "group_3.a"));
        assert!(!fields.iter().any(|f| f.name == "group_3.b"));
    }
}

#[test]
fn flattened_annotations() {
    for compressed in [false, true] {
        let base = build(&two_pages(), compressed);
        let source_bytes = build(&annotated_source(), compressed);
        let source = Document::parse(&source_bytes).unwrap();
        let updated = append_with(&base, &[Source::document(&source)], Annotations::Flatten).unwrap();
        check_appended(&base, &updated, 2);
        let doc = Document::parse(&updated).unwrap();
        assert!(annotations_of(&doc, 2).is_empty() && annotations_of(&doc, 3).is_empty());
        let text = &page_texts(&updated)[2];
        for shown in ["Page one", "Stamped", "Ada", "Signed"] {
            assert!(text.contains(shown), "{shown} in {text:?}");
        }
        assert!(!text.contains("Hidden"));
        assert!(doc.catalog().unwrap().get("AcroForm").is_none(), "no fields added");
        // The appearance without /Subtype is drawn as a form XObject.
        let page = doc.page(2).unwrap();
        let xobjects = doc
            .resolve_dict(page.resources().unwrap().get("XObject").unwrap())
            .unwrap();
        assert_eq!(xobjects.len(), 3, "the stamp, the text field and the signature");
        for (_, x) in xobjects.iter() {
            assert_eq!(doc.resolve_dict(x).unwrap().get_name("Subtype"), Some(&b"Form"[..]));
        }
        // The second page had no appearance to draw.
        assert_eq!(page_texts(&updated)[3], page_texts(&source_bytes)[1]);
    }
}

#[test]
fn removed_annotations() {
    let base = two_pages().build();
    let source_bytes = annotated_source().build();
    let source = Document::parse(&source_bytes).unwrap();
    let updated = append_with(&base, &[Source::document(&source)], Annotations::Remove).unwrap();
    check_appended(&base, &updated, 2);
    assert_eq!(page_texts(&updated)[2..], page_texts(&source_bytes)[..]);
    let doc = Document::parse(&updated).unwrap();
    assert!(annotations_of(&doc, 2).is_empty() && annotations_of(&doc, 3).is_empty());
    assert!(doc.catalog().unwrap().get("AcroForm").is_none());
    let revision = &updated[base.len()..];
    assert!(find_bytes(revision, b"Stamped").is_none(), "appearances are not copied");
}

/// One page drawing in two layers: `L1` (off in the source) and `L2` (on).
fn layered_source() -> Vec<u8> {
    let mut b = PdfBuilder::new();
    b.set(
        1,
        "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R 7 0 R] /D << /OFF [6 0 R] >> >> >>",
    );
    b.set(2, "<< /Type /Pages /Kids [5 0 R] /Count 1 >>");
    b.set(3, HELVETICA);
    b.set_stream(
        4,
        "",
        b"/OC /L1 BDC BT /F1 12 Tf 72 720 Td (Off) Tj ET EMC /OC /L2 BDC BT /F1 12 Tf 72 700 Td (On) Tj ET EMC",
    );
    b.set(
        5,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 3 0 R >> /Properties << /L1 6 0 R /L2 7 0 R >> >> >>",
    );
    b.set(6, "<< /Type /OCG /Name (Notes) >>");
    b.set(7, "<< /Type /OCG /Name (Drawing) >>");
    b.root(1);
    b.build()
}

#[test]
fn layers_join_the_targets_optional_content() {
    let source_bytes = layered_source();
    let source = Document::parse(&source_bytes).unwrap();
    fn refs<'a>(doc: &Document<'a>, obj: &Object<'a>) -> Vec<ObjId> {
        doc.deref(obj)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o.as_reference().unwrap())
            .collect()
    }
    let layer_named = |doc: &Document<'_>, id: ObjId, name: &[u8]| {
        doc.resolve_dict(&Object::Reference(id))
            .unwrap()
            .get("Name")
            .and_then(Object::as_string)
            == Some(name)
    };

    // A target without layers gets /OCProperties.
    let base = two_pages().build();
    let updated = append_to(&base, &[Source::document(&source)]).unwrap();
    check_appended(&base, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    let props = doc
        .resolve_dict(doc.catalog().unwrap().get("OCProperties").unwrap())
        .unwrap();
    let groups = refs(&doc, props.get("OCGs").unwrap());
    assert_eq!(groups.len(), 2);
    let config = doc.resolve_dict(props.get("D").unwrap()).unwrap();
    let off = refs(&doc, config.get("OFF").unwrap());
    assert_eq!(off.len(), 1);
    assert!(layer_named(&doc, off[0], b"Notes"), "off as in its source");

    // A target with layers, a base state OFF and an /Order.
    let mut b = two_pages();
    b.set(1, "<< /Type /Catalog /Pages 2 0 R /OCProperties 9 0 R >>");
    b.set(8, "<< /Type /OCG /Name (Own) >>");
    b.set(
        9,
        "<< /OCGs [8 0 R] /D << /BaseState /OFF /ON [8 0 R] /Order [8 0 R] >> >>",
    );
    let base = b.build();
    let updated = append_to(&base, &[Source::document(&source)]).unwrap();
    check_appended(&base, &updated, 1);
    let revision = &updated[base.len()..];
    assert!(
        rewrites(revision, 9) && !rewrites(revision, 1),
        "only the properties change"
    );
    let doc = Document::parse(&updated).unwrap();
    let props = doc.resolve_dict(&Object::Reference(ObjId::new(9, 0))).unwrap();
    assert_eq!(refs(&doc, props.get("OCGs").unwrap()).len(), 3);
    let config = doc.resolve_dict(props.get("D").unwrap()).unwrap();
    let on = refs(&doc, config.get("ON").unwrap());
    assert_eq!(on.len(), 2);
    assert!(layer_named(&doc, on[1], b"Drawing"));
    assert_eq!(refs(&doc, config.get("Order").unwrap()).len(), 3);
}

#[test]
fn the_version_rises_to_the_sources() {
    let source_bytes = inheriting_source().build(); // %PDF-1.7
    let source = Document::parse(&source_bytes).unwrap();
    let mut base = two_pages().build();
    base[..8].copy_from_slice(b"%PDF-1.4");
    let updated = append_to(&base, &[Source::pages(&source, [0])]).unwrap();
    check_appended(&base, &updated, 1);
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(doc.catalog().unwrap().get_name("Version"), Some(&b"1.7"[..]));

    let base = two_pages().build();
    let updated = append_to(&base, &[Source::pages(&source, [0])]).unwrap();
    assert!(
        !rewrites(&updated[base.len()..], 1),
        "already 1.7: the catalog is unchanged"
    );
}

// ------------------------------------------------------------------ images

/// A JPEG made of headers only (no image data): `w` × `h`, `components`,
/// with the segments `extra` (marker, body) before the frame header. Enough
/// for an image that goes in as it is.
fn jpeg_header(w: u16, h: u16, components: u8, extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut d = vec![0xFF, 0xD8];
    for (marker, body) in extra {
        d.extend_from_slice(&[0xFF, *marker]);
        d.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        d.extend_from_slice(body);
    }
    d.extend_from_slice(&[0xFF, 0xC0, 0x00, 8 + 3 * components, 8]);
    d.extend_from_slice(&h.to_be_bytes());
    d.extend_from_slice(&w.to_be_bytes());
    d.push(components);
    for i in 0..components {
        d.extend_from_slice(&[i + 1, 0x11, 0]);
    }
    d.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
    d
}

/// A JFIF APP0 body with a density in dots per inch.
fn jfif(dpi: u16) -> (u8, Vec<u8>) {
    let mut body = b"JFIF\0\x01\x01\x01".to_vec();
    body.extend_from_slice(&dpi.to_be_bytes());
    body.extend_from_slice(&dpi.to_be_bytes());
    body.extend_from_slice(&[0, 0]);
    (0xE0, body)
}

/// An EXIF APP1 body holding only an orientation (big-endian TIFF).
fn exif(orientation: u16) -> (u8, Vec<u8>) {
    let mut body = b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01".to_vec();
    body.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1]);
    body.extend_from_slice(&orientation.to_be_bytes());
    body.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    (0xE1, body)
}

/// A real, decodable baseline JPEG: `w` × `h` gray pixels, all 128 (every
/// coefficient zero), with one-code Huffman tables (DC category 0 and AC
/// end-of-block are both coded `0`), and the segments `extra` first.
fn gray_jpeg(w: u16, h: u16, extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut d = vec![0xFF, 0xD8];
    let mut segment = |marker: u8, body: &[u8]| {
        d.extend_from_slice(&[0xFF, marker]);
        d.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        d.extend_from_slice(body);
    };
    for (marker, body) in extra {
        segment(*marker, body);
    }
    let mut dqt = vec![0];
    dqt.extend_from_slice(&[1; 64]);
    segment(0xDB, &dqt);
    let mut sof = vec![8];
    sof.extend_from_slice(&h.to_be_bytes());
    sof.extend_from_slice(&w.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    segment(0xC0, &sof);
    let mut dht = Vec::new();
    for class in [0x00, 0x10] {
        dht.push(class);
        dht.push(1); // One code of length 1...
        dht.extend_from_slice(&[0; 15]);
        dht.push(0); // ...for symbol 0.
    }
    segment(0xC4, &dht);
    segment(0xDA, &[1, 1, 0x00, 0, 63, 0]);
    let blocks = usize::from(w).div_ceil(8) * usize::from(h).div_ceil(8);
    let bits = blocks * 2;
    d.extend(std::iter::repeat_n(0u8, bits / 8));
    if bits % 8 != 0 {
        d.push(0xFF >> (bits % 8)); // Padded with 1 bits.
    }
    d.extend_from_slice(&[0xFF, 0xD9]);
    d
}

/// A PNG file from filtered scanlines (`raw`), with extra chunks.
fn png(w: u32, h: u32, depth: u8, color: u8, raw: &[u8], extra: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0; 4]);
    };
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[depth, color, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    for (kind, body) in extra {
        chunk(kind, body);
    }
    chunk(b"IDAT", &zlib(raw));
    chunk(b"IEND", &[]);
    out
}

/// `w` × `h` RGB pixels (a gradient) as unfiltered PNG scanlines.
fn rgb_rows(w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            raw.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 90]);
        }
    }
    raw
}

/// A `pHYs` chunk for `dpi`.
fn phys(dpi: f64) -> (&'static [u8; 4], Vec<u8>) {
    let ppm = (dpi / 0.0254).round() as u32;
    let mut body = ppm.to_be_bytes().to_vec();
    body.extend_from_slice(&ppm.to_be_bytes());
    body.push(1);
    (b"pHYs", body)
}

fn append_images(pdf: &[u8], sources: &[Source<'_, '_>], options: &AppendOptions) -> pdfrs::Result<Vec<u8>> {
    append::append(&Document::parse(pdf).unwrap(), sources, options)
}

/// The image XObject `/Im0` of page `page` and its content stream.
fn image_of<'a>(doc: &Document<'a>, page: usize) -> (pdfrs::Stream<'a>, String) {
    let p = doc.page(page).unwrap();
    let xobjects = doc
        .resolve_dict(p.resources().unwrap().get("XObject").unwrap())
        .unwrap();
    let Object::Stream(image) = doc.deref(xobjects.get("Im0").unwrap()).unwrap() else {
        panic!("/Im0 is a stream")
    };
    // `page_content` ends each content stream with a line break of its own.
    let mut content = String::from_utf8(doc.page_content(&p).unwrap()).unwrap();
    content.pop();
    (image, content)
}

#[test]
fn jpeg_images_go_in_as_they_are() {
    for compressed in [false, true] {
        let base = build(&two_pages(), compressed);
        let jpeg = jpeg_header(600, 400, 3, &[]);
        let updated = append_to(&base, &[Source::image(&jpeg)]).unwrap();
        check_appended(&base, &updated, 1);
        let doc = Document::parse(&updated).unwrap();
        // 72 dpi (no density): one point per pixel.
        assert_eq!(doc.page(2).unwrap().media_box(), Rect::new(0.0, 0.0, 600.0, 400.0));
        let (image, content) = image_of(&doc, 2);
        assert_eq!(image.dict.get_name("Filter"), Some(&b"DCTDecode"[..]));
        assert_eq!(image.dict.get_name("ColorSpace"), Some(&b"DeviceRGB"[..]));
        assert_eq!(
            (image.dict.get_i64("Width"), image.dict.get_i64("Height")),
            (Some(600), Some(400))
        );
        assert_eq!(image.raw_data(), &jpeg[..], "the JPEG data untouched");
        assert_eq!(content, "q 600 0 0 400 0 0 cm /Im0 Do Q\n");
    }
}

#[test]
fn image_pages_follow_the_resolution_bounded_to_a4() {
    let base = two_pages().build();
    let keep = AppendOptions::default().with_max_image_dpi(None);
    // An A4 scan at 300 dpi: an A4 page.
    let scan = jpeg_header(2480, 3508, 1, &[jfif(300)]);
    // A large landscape photo without resolution: bounded to A4 landscape,
    // its 4:3 proportions kept.
    let photo = jpeg_header(4000, 3000, 3, &[]);
    // A small image at 144 dpi: half its pixel size.
    let small = jpeg_header(100, 50, 3, &[jfif(144)]);
    let sources = [Source::image(&scan), Source::image(&photo), Source::image(&small)];
    let updated = append_images(&base, &sources, &keep).unwrap();
    check_appended(&base, &updated, 3);
    let doc = Document::parse(&updated).unwrap();
    let scan_box = doc.page(2).unwrap().media_box();
    assert!((scan_box.width() - 595.2).abs() < 0.1 && (scan_box.height() - A4.1).abs() < 0.01);
    let photo_box = doc.page(3).unwrap().media_box();
    assert!((photo_box.height() - A4.0).abs() < 0.01, "{photo_box:?}");
    assert!((photo_box.width() / photo_box.height() - 4.0 / 3.0).abs() < 0.001);
    assert_eq!(doc.page(4).unwrap().media_box(), Rect::new(0.0, 0.0, 50.0, 25.0));
}

#[test]
fn exif_orientation_turns_the_image_upright() {
    let base = two_pages().build();
    // Stored 600 × 400, shown turned 90° clockwise: a 400 × 600 page.
    let cases = [
        (1, "600 0 0 400 0 0", (600.0, 400.0)),
        (3, "-600 0 0 -400 600 400", (600.0, 400.0)),
        (6, "0 -600 400 0 0 600", (400.0, 600.0)),
        (8, "0 600 -400 0 400 0", (400.0, 600.0)),
    ];
    for (orientation, matrix, (w, h)) in cases {
        let jpeg = jpeg_header(600, 400, 3, &[exif(orientation)]);
        let updated = append_to(&base, &[Source::image(&jpeg)]).unwrap();
        let doc = Document::parse(&updated).unwrap();
        assert_eq!(
            doc.page(2).unwrap().media_box(),
            Rect::new(0.0, 0.0, w, h),
            "{orientation}"
        );
        let (_, content) = image_of(&doc, 2);
        assert_eq!(content, format!("q {matrix} cm /Im0 Do Q\n"), "{orientation}");
    }
}

#[test]
fn fine_images_are_downsampled() {
    let base = two_pages().build();
    // 1600 × 1200 at 300 dpi: a 384 × 288 pt page.
    let jpeg = gray_jpeg(1600, 1200, &[jfif(300)]);
    for (dpi, size) in [(Some(72), (384, 288)), (Some(150), (800, 600)), (None, (1600, 1200))] {
        let options = AppendOptions::default().with_max_image_dpi(dpi);
        let updated = append_images(&base, &[Source::image(&jpeg)], &options).unwrap();
        check_appended(&base, &updated, 1);
        let doc = Document::parse(&updated).unwrap();
        assert_eq!(doc.page(2).unwrap().media_box(), Rect::new(0.0, 0.0, 384.0, 288.0));
        let (image, _) = image_of(&doc, 2);
        let dims = (
            image.dict.get_i64("Width").unwrap(),
            image.dict.get_i64("Height").unwrap(),
        );
        assert_eq!(dims, size, "{dpi:?}");
        assert_eq!(image.dict.get_name("Filter"), Some(&b"DCTDecode"[..]));
        assert_eq!(image.dict.get_name("ColorSpace"), Some(&b"DeviceGray"[..]));
        assert!(image.raw_data().starts_with(&[0xFF, 0xD8]));
        if dpi.is_none() {
            assert_eq!(image.raw_data(), &jpeg[..]);
        }
    }
    // A PNG at 144 dpi, 400 × 400: a page of about 200 × 200 pt (pHYs holds
    // whole pixels per metre: 5669, 143.99 dpi), one pixel per point.
    let png = png(400, 400, 8, 2, &rgb_rows(400, 400), &[phys(144.0)]);
    let updated = append_to(&base, &[Source::image(&png)]).unwrap();
    let doc = Document::parse(&updated).unwrap();
    let side = doc.page(2).unwrap().media_box().width();
    assert!((side - 200.0).abs() < 0.02, "{side}");
    let pixels = side.ceil() as i64;
    let (image, _) = image_of(&doc, 2);
    assert_eq!(
        (image.dict.get_i64("Width"), image.dict.get_i64("Height")),
        (Some(pixels), Some(pixels))
    );
    assert_eq!(doc.decode_stream(&image).unwrap().len() as i64, pixels * pixels * 3);
}

#[test]
fn png_images() {
    let base = two_pages().build();
    // RGB, 8 bits: the PNG data as it is, with the PNG predictor.
    let raw = rgb_rows(3, 2);
    let rgb = png(3, 2, 8, 2, &raw, &[]);
    // Palette with a transparent entry, and 16-bit gray: decoded.
    let palette = png(
        3,
        1,
        8,
        3,
        &[0, 0, 1, 0],
        &[(b"PLTE", vec![255, 0, 0, 0, 0, 255]), (b"tRNS", vec![255, 0])],
    );
    let gray16 = png(2, 1, 16, 0, &[0, 0xFF, 0xFF, 0x80, 0x00], &[]);
    let sources = [Source::image(&rgb), Source::image(&palette), Source::image(&gray16)];
    let updated = append_to(&base, &sources).unwrap();
    check_appended(&base, &updated, 3);
    let doc = Document::parse(&updated).unwrap();

    let (image, _) = image_of(&doc, 2);
    assert_eq!(image.dict.get_name("Filter"), Some(&b"FlateDecode"[..]));
    let parms = doc.resolve_dict(image.dict.get("DecodeParms").unwrap()).unwrap();
    assert_eq!(
        (parms.get_i64("Predictor"), parms.get_i64("Colors")),
        (Some(15), Some(3))
    );
    let pixels: Vec<u8> = raw.chunks(10).flat_map(|row| row[1..].to_vec()).collect();
    assert_eq!(&doc.decode_stream(&image).unwrap()[..], &pixels[..]);

    let (image, _) = image_of(&doc, 3);
    assert_eq!(image.dict.get_name("ColorSpace"), Some(&b"DeviceRGB"[..]));
    assert_eq!(
        &doc.decode_stream(&image).unwrap()[..],
        &[255, 0, 0, 0, 0, 255, 255, 0, 0]
    );
    let Object::Stream(mask) = doc.deref(image.dict.get("SMask").unwrap()).unwrap() else {
        panic!("/SMask is a stream")
    };
    assert_eq!(mask.dict.get_name("ColorSpace"), Some(&b"DeviceGray"[..]));
    assert_eq!(&doc.decode_stream(&mask).unwrap()[..], &[255, 0, 255]);

    let (image, _) = image_of(&doc, 4);
    assert_eq!(image.dict.get_i64("BitsPerComponent"), Some(8));
    assert_eq!(&doc.decode_stream(&image).unwrap()[..], &[255, 128]);
}

#[test]
fn transparency_raises_the_version_to_pdf_1_4() {
    let mut base = two_pages().build();
    base[..8].copy_from_slice(b"%PDF-1.3");
    let alpha = png(1, 1, 8, 6, &[0, 1, 2, 3, 128], &[]);
    let updated = append_to(&base, &[Source::image(&alpha)]).unwrap();
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(doc.catalog().unwrap().get_name("Version"), Some(&b"1.4"[..]));
    // Without transparency, the version stays.
    let opaque = png(1, 1, 8, 2, &[0, 1, 2, 3], &[]);
    let updated = append_to(&base, &[Source::image(&opaque)]).unwrap();
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(doc.catalog().unwrap().get_name("Version"), None);
}

#[test]
fn images_in_tagged_documents() {
    let jpeg = jpeg_header(100, 100, 1, &[]);
    // Untagged: the image alone, even with alternative text.
    let base = two_pages().build();
    let updated = append_to(&base, &[Source::image(&jpeg).with_alt_text("A square")]).unwrap();
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(image_of(&doc, 2).1, "q 100 0 0 100 0 0 cm /Im0 Do Q\n");
    assert!(doc.catalog().unwrap().get("StructTreeRoot").is_none());

    // Tagged: an artifact, or a figure with alternative text.
    let base = tagged_form(true);
    let sources = [
        Source::image(&jpeg),
        Source::image(&jpeg).with_alt_text("A gray square"),
    ];
    let updated = append_to(&base, &sources).unwrap();
    check_appended(&base, &updated, 2);
    let doc = Document::parse(&updated).unwrap();
    assert_eq!(
        image_of(&doc, 1).1,
        "/Artifact BMC\nq 100 0 0 100 0 0 cm /Im0 Do Q\nEMC\n"
    );
    assert!(doc.page(1).unwrap().dict().get("StructParents").is_none());
    let figure_page = doc.page(2).unwrap();
    assert_eq!(
        image_of(&doc, 2).1,
        "/Figure <</MCID 0>> BDC\nq 100 0 0 100 0 0 cm /Im0 Do Q\nEMC\n"
    );
    // The page's parent-tree entry (key 3, the next free one) holds the
    // figure, a new last kid of the document element.
    assert_eq!(figure_page.dict().get_i64("StructParents"), Some(3));
    let root = doc
        .resolve_dict(doc.catalog().unwrap().get("StructTreeRoot").unwrap())
        .unwrap();
    assert_eq!(root.get_i64("ParentTreeNextKey"), Some(4));
    let entries = tree_entries(&doc, root.get("ParentTree").unwrap(), "Nums");
    let (_, entry) = entries.iter().find(|(k, _)| k.as_i64() == Some(3)).unwrap();
    let element_ref = doc.deref(entry).unwrap().as_array().unwrap()[0].clone();
    let element = doc.resolve_dict(&element_ref).unwrap();
    assert_eq!(element.get_name("S"), Some(&b"Figure"[..]));
    assert_eq!(element.get_i64("K"), Some(0));
    assert_eq!(element.get("Pg").unwrap().as_reference(), figure_page.id());
    let alt = doc.deref(element.get("Alt").unwrap()).unwrap();
    assert_eq!(alt.as_string(), Some(&b"A gray square"[..]));
    let document = doc.resolve_dict(&Object::Reference(ObjId::new(8, 0))).unwrap();
    let kids = doc.deref(document.get("K").unwrap()).unwrap();
    assert_eq!(kids.as_array().unwrap().last().unwrap(), &element_ref);
}

#[test]
fn image_refusals() {
    let base = two_pages().build();
    let refused = |sources: &[Source<'_, '_>], options: &AppendOptions| {
        let err = append_images(&base, sources, options).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
    };
    let defaults = AppendOptions::default();
    refused(&[Source::image(b"GIF89a")], &defaults);
    refused(&[Source::image(b"\x89PNG\r\n\x1a\n")], &defaults);
    // 12-bit and lossless JPEGs: not for PDF.
    let mut twelve = jpeg_header(10, 10, 1, &[]);
    twelve[6] = 12;
    refused(&[Source::image(&twelve)], &defaults);
    let mut lossless = jpeg_header(10, 10, 1, &[]);
    lossless[3] = 0xC3;
    refused(&[Source::image(&lossless)], &defaults);
    // A header-only JPEG cannot be decoded to downsample it.
    let big = jpeg_header(5000, 5000, 3, &[]);
    refused(&[Source::image(&big)], &defaults);
    // Alternative text on a page source, bad options.
    refused(&[blank_a4().with_alt_text("x")], &defaults);
    let jpeg = jpeg_header(10, 10, 1, &[]);
    refused(&[Source::image(&jpeg)], &defaults.clone().with_jpeg_quality(0));
    refused(&[Source::image(&jpeg)], &defaults.clone().with_max_image_dpi(Some(0)));
}

/// A fixture image of `tests/data/images`.
fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/images")
        .join(name);
    std::fs::read(path).unwrap()
}

#[test]
fn progressive_and_cmyk_jpegs() {
    let base = two_pages().build();
    let (rgb, gray, cmyk) = (fixture("rgb.jpg"), fixture("gray.jpg"), fixture("cmyk.jpg"));
    let sources = [Source::image(&rgb), Source::image(&gray), Source::image(&cmyk)];
    // As they are (MuPDF's JFIF headers say 96 dpi: above the default
    // maximum): Adobe CMYK keeps its inverted values through /Decode.
    let keep = AppendOptions::default().with_max_image_dpi(None);
    let updated = append_images(&base, &sources, &keep).unwrap();
    check_appended(&base, &updated, 3);
    let doc = Document::parse(&updated).unwrap();
    let spaces = [&b"DeviceRGB"[..], b"DeviceGray", b"DeviceCMYK"];
    for (i, (space, data)) in spaces.iter().zip([&rgb, &gray, &cmyk]).enumerate() {
        let (image, _) = image_of(&doc, 2 + i);
        assert_eq!(image.dict.get_name("ColorSpace"), Some(*space));
        assert_eq!(image.raw_data(), &data[..]);
    }
    let (cmyk_image, _) = image_of(&doc, 4);
    let decode = doc.deref(cmyk_image.dict.get("Decode").unwrap()).unwrap();
    assert_eq!(decode.as_array().unwrap().len(), 8);

    // Downsampled (decoded, then encoded as baseline JPEG): CMYK becomes RGB.
    let half = AppendOptions::default().with_max_image_dpi(Some(18));
    let updated = append_images(&base, &sources, &half).unwrap();
    check_appended(&base, &updated, 3);
    let doc = Document::parse(&updated).unwrap();
    for (i, space) in [&b"DeviceRGB"[..], b"DeviceGray", b"DeviceRGB"].iter().enumerate() {
        let (image, _) = image_of(&doc, 2 + i);
        let page = doc.page(2 + i).unwrap().media_box();
        let width = image.dict.get_i64("Width").unwrap() as f64;
        assert!(
            width < page.width() / 2.0 + 1.0,
            "{width} pixels on {} pt",
            page.width()
        );
        assert_eq!(image.dict.get_name("ColorSpace"), Some(*space));
        assert!(image.dict.get("Decode").is_none());
        assert_eq!(&image.raw_data()[..2], &[0xFF, 0xD8]);
    }
}
