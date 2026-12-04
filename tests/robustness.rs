//! Hostile and damaged input must never panic, hang or exhaust memory.
//!
//! This is a cheap, deterministic fuzzer that runs on every `cargo test`.
//! (A coverage-guided `cargo fuzz` target can complement it later.)

mod common;

use common::*;
use pdfrs::{Document, ParseOptions};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// New fields of every type, some below the sample form's fields.
#[cfg(feature = "form")]
fn new_fields() -> Vec<pdfrs::form::NewField> {
    use pdfrs::form::{ChoiceOption, FieldValue, NewField};
    let r = |y: f64| pdfrs::Rect::new(100.0, y, 200.0, y + 20.0);
    vec![
        NewField::text("address.zip", 0, r(100.0)).with_value(FieldValue::Text("1".into())),
        NewField::text("new.text", 0, r(130.0)),
        NewField::check_box("new.check", 0, r(160.0)).with_value(FieldValue::State("Yes".into())),
        NewField::radio_buttons("radio")
            .with_button(0, r(190.0), "a")
            .with_button(0, r(220.0), "b"),
        NewField::list_box("list", 0, r(250.0), [ChoiceOption::new("a", "A")]),
        NewField::signature("signature", 0, r(280.0)),
    ]
}

/// Parses and extracts everything, ignoring errors: only panics fail.
fn exercise(data: &[u8]) {
    let options = ParseOptions::default().with_max_decoded_stream_size(1 << 22);
    if let Ok(doc) = Document::parse_with(data, options) {
        let _ = doc.extract_text();
        let mut extractor = pdfrs::text::TextExtractor::new(&doc);
        let _ = extractor.search("o", &pdfrs::text::SearchOptions::default());
        let _ = extractor.page_glyphs(0);
        let _ = doc.signatures();
        let _ = doc.docmdp_permissions();
        #[cfg(feature = "form")]
        {
            let _ = doc.form_fields();
            // Filling any field the damaged document still has: a result
            // must always parse again, without repair.
            use pdfrs::form::{AppearanceMode, FieldValue, FillOptions};
            let options = FillOptions::default().with_appearances(AppearanceMode::NeedAppearances);
            for (name, value) in [
                ("Name", FieldValue::Text("x".into())),
                ("agree", FieldValue::State("Off".into())),
                ("color", FieldValue::State("Red".into())),
                ("langs", FieldValue::Choices(vec!["en".into()])),
            ] {
                if let Ok(filled) = pdfrs::form::fill(&doc, &[(name, value)], &options) {
                    let reread = Document::parse(&filled).expect("filled output parses");
                    assert!(!reread.is_repaired(), "filled output needs no repair");
                    let _ = reread.form_fields();
                }
            }
            // Generated appearances read /DA, /DR, /Rect, /MK and /BS from
            // the damaged document; a reset touches every field.
            let generate = FillOptions::default().with_remove_xfa(true);
            let flatten = pdfrs::form::FlattenOptions::default().with_remove_xfa(true);
            let add = pdfrs::form::AddOptions::default().with_remove_xfa(true);
            let results = [
                pdfrs::form::fill(&doc, &[("Name", FieldValue::Text("x".into()))], &generate),
                pdfrs::form::reset(&doc, None, &generate),
                pdfrs::form::reset(&doc, None, &options),
                // Flattening reads appearance streams, /BBox, /Matrix,
                // /Annots, /Contents and the resources; removing walks the
                // field tree.
                pdfrs::form::flatten_all_except(&doc, &[], &flatten),
                pdfrs::form::flatten(&doc, &["address"], &flatten),
                pdfrs::form::remove(&doc, &["Name", "address.city"], &flatten),
                pdfrs::form::remove(&doc, &["name", "check"], &flatten),
                // Adding fields walks the field tree, /DR, /Annots and the
                // structure tree.
                pdfrs::form::add_fields(&doc, &new_fields(), &add),
            ];
            for result in results.into_iter().flatten() {
                let reread = Document::parse(&result).expect("filled output parses");
                assert!(!reread.is_repaired(), "filled output needs no repair");
            }
        }
        let options = pdfrs::sign::SignOptions::default().with_reserved_size(16);
        if let Ok(prepared) = pdfrs::sign::prepare(&doc, &options) {
            assert_eq!(prepared.signed_data().len() + 2 + 2 * 16, prepared.to_vec().len());
            let signed = prepared.embed(&[1, 2, 3]).expect("fits the reserved space");
            // A successfully signed document must always be readable again.
            let reread = Document::parse(&signed).expect("signed output parses");
            let _ = reread.signatures();
        }
        // Visible widgets (they join the structure of tagged documents).
        let place = pdfrs::Rect::new(0.0, 0.0, 9.0, 9.0);
        let widgets = options.clone().with_additional_widget(0, place);
        let visible = options.clone().with_rect(place).with_tooltip("Signature");
        for options in [widgets, visible] {
            if let Ok(prepared) = pdfrs::sign::prepare(&doc, &options) {
                let signed = prepared.embed(&[1]).expect("fits the reserved space");
                let reread = Document::parse(&signed).expect("signed output with widgets parses");
                assert!(!reread.is_repaired(), "signed output needs no repair");
                let _ = reread.signatures();
            }
        }
        // Filling an existing field (the usual names of empty fields), with
        // its seed value, and locking the document.
        for name in ["Signature1", "Signature2", "Approvals.Manager"] {
            let _ = doc.seed_value(name);
            let existing = options.clone().with_create_field(false).with_field_name(name);
            for existing in [existing.clone(), existing.with_lock_document(true)] {
                if let Ok(prepared) = pdfrs::sign::prepare(&doc, &existing) {
                    let signed = prepared.embed(&[1]).expect("fits the reserved space");
                    let reread = Document::parse(&signed).expect("signed existing field parses");
                    let _ = reread.signatures();
                    let _ = reread.docmdp_permissions();
                }
            }
        }
        #[cfg(feature = "append")]
        {
            // Appending reads the root of the page tree and the signature
            // fields; a result must always parse again, without repair, with
            // the new page last.
            use pdfrs::append::{Annotations, AppendOptions, Source};
            let sources = [Source::blank(100.0, 200.0)];
            if let Ok(updated) = pdfrs::append::append(&doc, &sources, &AppendOptions::default()) {
                let reread = Document::parse(&updated).expect("appended output parses");
                assert!(!reread.is_repaired(), "appended output needs no repair");
                let _ = reread.page_count();
            }
            // The damaged document as a source too (appended to itself):
            // the copy walks its pages, resources, annotations, fields,
            // destinations and layers.
            for mode in [Annotations::Keep, Annotations::Flatten, Annotations::Remove] {
                let options = AppendOptions::default().with_annotations(mode);
                if let Ok(updated) = pdfrs::append::append(&doc, &[Source::document(&doc)], &options) {
                    let reread = Document::parse(&updated).expect("appended output parses");
                    assert!(!reread.is_repaired(), "appended output needs no repair");
                    let _ = reread.extract_text();
                }
            }
        }
        #[cfg(feature = "pades")]
        {
            // Verification must cope with any (corrupted) signature value.
            let _ = doc.verify_signatures();
        }
        if let Ok(n) = doc.page_count() {
            for i in 0..n.min(4) {
                if let Ok(page) = doc.page(i) {
                    let _ = doc.page_content(&page);
                }
            }
        }
    }
}

fn seeds() -> Vec<Vec<u8>> {
    let builder = text_document(&[
        "BT /F1 12 Tf 72 720 Td (Hello) Tj [(W) -300 (orld)] TJ 0 -14 Td (line) Tj ET",
        "q 1 0 0 1 10 10 cm BT /F1 9 Tf 1 0 0 1 50 50 Tm <414243> Tj ET Q",
    ]);
    let mut type0 = PdfBuilder::new();
    let catalog = type0.reserve();
    let tree = type0.reserve();
    let cmap = type0.add_flate_stream(
        "",
        b"1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0001> <0005> <0041> endbfrange",
    );
    let font = type0.add(&format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H /ToUnicode {cmap} 0 R /DescendantFonts [<< /Subtype /CIDFontType2 /W [1 [500 600]] >>] >>"
    ));
    let content = type0.add_flate_stream("", b"BT /F1 12 Tf 72 720 Td <000100020003> Tj ET");
    let page = type0.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
    ));
    type0.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    type0.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    type0.root(catalog);

    // Type0 font without ToUnicode: text comes from the embedded TrueType
    // program (stored uncompressed so mutations reach the font parser).
    let mut embedded = PdfBuilder::new();
    let catalog = embedded.reserve();
    let tree = embedded.reserve();
    let program = embedded.add_stream("", &truetype_with_cmap(&[('A', 1), ('B', 2), ('C', 3)]));
    let font = embedded.add(&format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H /DescendantFonts [<< /Subtype /CIDFontType2 /CIDToGIDMap /Identity /FontDescriptor << /Type /FontDescriptor /FontFile2 {program} 0 R >> >>] >>"
    ));
    let content = embedded.add_stream("", b"BT /F1 12 Tf 72 720 Td <000100020003> Tj ET");
    let page = embedded.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
    ));
    embedded.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    embedded.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    embedded.root(catalog);

    // An empty signature field with a seed value and a field lock.
    let form = document_with_empty_signature_fields_and(
        &[(
            "Signature1",
            [50.0, 50.0, 250.0, 110.0],
            "/SV 8 0 R /Lock << /Type /SigFieldLock /Action /Include /Fields [(Signature1)] >>",
        )],
        &["<< /Type /SV /Ff 8 /Reasons [(.)] /MDP << /P 0 >> /LockDocument /auto \
           /Cert << /Ff 8 /SubjectDN [<< /CN (Alice) >>] /KeyUsage [(1X)] /SignaturePolicyOID (1.2.3) >> >>"],
        false,
    );

    // Annotations for appending: links (explicit and named destinations),
    // a note with its popup, a stamp with an appearance, and a layer.
    let mut annotated = PdfBuilder::new();
    annotated.set(
        1,
        "<< /Type /Catalog /Pages 2 0 R /Names << /Dests << /Names [(two) [6 0 R /Fit]] >> >> \
         /Dests << /one [5 0 R /Fit] >> /OCProperties << /OCGs [12 0 R] /D << /OFF [12 0 R] >> >> >>",
    );
    annotated.set(2, "<< /Type /Pages /Kids [5 0 R 6 0 R] /Count 2 /Rotate 90 >>");
    annotated.set(3, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    annotated.set_stream(4, "", b"/OC /L BDC BT /F1 12 Tf 72 720 Td (Layered) Tj ET EMC");
    let page = |annots: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R \
             /Resources << /Font << /F1 3 0 R >> /Properties << /L 12 0 R >> >> /Annots [{annots}] >>"
        )
    };
    annotated.set(5, &page("7 0 R 8 0 R 9 0 R 10 0 R"));
    annotated.set(6, &page("11 0 R"));
    annotated.set(
        7,
        "<< /Type /Annot /Subtype /Link /Rect [0 0 9 9] /A << /S /GoTo /D (two) >> >>",
    );
    annotated.set(8, "<< /Type /Annot /Subtype /Text /Rect [9 9 20 20] /Popup 9 0 R >>");
    annotated.set(
        9,
        "<< /Type /Annot /Subtype /Popup /Rect [20 20 90 90] /Parent 8 0 R >>",
    );
    annotated.set(
        10,
        "<< /Type /Annot /Subtype /Stamp /Rect [10 100 110 120] /F 20 /OC 12 0 R /AP << /N 13 0 R >> >>",
    );
    annotated.set(11, "<< /Type /Annot /Subtype /Link /Rect [0 0 9 9] /Dest /one >>");
    annotated.set(12, "<< /Type /OCG /Name (Layer) >>");
    annotated.set_stream(
        13,
        "/Subtype /Form /BBox [0 0 100 20] /Matrix [0 1 -1 0 20 0] /Resources << /Font << /F1 3 0 R >> >>",
        b"BT /F1 9 Tf 2 5 Td (Stamp) Tj ET",
    );
    annotated.root(1);

    vec![
        builder.build(),
        builder.build_compressed(),
        type0.build(),
        type0.build_compressed(),
        form,
        sample_form(false),
        tagged_form(true),
        annotated.build(),
        // Last: `embedded_program_seed_extracts_text` checks it.
        embedded.build(),
    ]
}

#[test]
fn embedded_program_seed_extracts_text() {
    // Guards the seed itself: if it stopped exercising the font parser, the
    // mutation tests below would silently lose coverage.
    let seed = seeds().pop().unwrap();
    assert_eq!(Document::parse(&seed).unwrap().extract_text().unwrap(), "ABC");
}

#[test]
fn random_byte_mutations() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for seed in seeds() {
        for _ in 0..400 {
            let mut data = seed.clone();
            for _ in 0..1 + rng.below(8) {
                let i = rng.below(data.len());
                data[i] = rng.next() as u8;
            }
            exercise(&data);
        }
    }
}

#[test]
fn structural_mutations() {
    // Replace bytes with PDF-significant characters, which reach deeper
    // into the parser than random bytes.
    const INTERESTING: &[u8] = b"()<>[]{}/%\\ \n\r0123456789RobjendstreamTj";
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in seeds() {
        for _ in 0..400 {
            let mut data = seed.clone();
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(data.len());
                data[i] = INTERESTING[rng.below(INTERESTING.len())];
            }
            exercise(&data);
        }
    }
}

#[test]
fn truncation_at_every_step() {
    for seed in seeds() {
        let step = (seed.len() / 200).max(1);
        for len in (0..seed.len()).step_by(step) {
            exercise(&seed[..len]);
        }
    }
}

#[test]
fn chunk_deletion_and_duplication() {
    let mut rng = Rng(42);
    for seed in seeds() {
        for _ in 0..200 {
            let a = rng.below(seed.len());
            let b = (a + rng.below(64)).min(seed.len());
            let mut deleted = seed[..a].to_vec();
            deleted.extend_from_slice(&seed[b..]);
            exercise(&deleted);
            let mut duplicated = seed[..b].to_vec();
            duplicated.extend_from_slice(&seed[a..]);
            exercise(&duplicated);
        }
    }
}

#[test]
fn pathological_constructs() {
    let deep_array = format!("1 0 obj {} endobj", "[".repeat(50_000));
    let deep_dict = format!("1 0 obj {} endobj", "<< /A ".repeat(50_000));
    let huge_numbers = "1 0 obj << /Length 99999999999999999999 /N -1 /First 4294967296 >> stream\nx\nendstream endobj";
    let self_ref = "1 0 obj 1 0 R endobj trailer << /Root 1 0 R >>";
    let huge_xref = "%PDF-1.7\nxref\n0 4294967295\ntrailer << /Root 1 0 R >>\nstartxref\n9\n%%EOF";
    let bad_objstm = "%PDF-1.7\n1 0 obj << /Type /ObjStm /N 999999999 /First 0 >> stream\n1 0 1 0 1 0\nendstream endobj trailer << /Root 2 0 R >>";
    for input in [
        &deep_array[..],
        &deep_dict,
        huge_numbers,
        self_ref,
        huge_xref,
        bad_objstm,
    ] {
        exercise(input.as_bytes());
    }
}

#[test]
fn pathological_content_streams() {
    let contents = [
        "q ".repeat(100_000),
        format!("BT /F1 12 Tf {} ET", "1 ".repeat(200_000)),
        format!("BT /F1 12 Tf 72 720 Td ({}) Tj ET", "(".repeat(10_000)),
        "BT /F1 1e308 Tf 1e308 0 0 1e308 0 0 Tm (overflow) Tj ET".to_owned(),
        "BT /F1 12 Tf 0 0 0 0 0 0 Tm (degenerate) Tj ET".to_owned(),
        "BI /W 99999 /H 99999 /BPC 8 /CS /RGB ID garbage".to_owned(),
    ];
    for content in &contents {
        exercise(&single_page(content));
    }
}

/// Damaged JPEG and PNG images, appended as pages, never panic, and what is
/// written parses without repair: truncations and random byte changes of
/// real JPEGs (progressive RGB, gray, Adobe CMYK, from `tests/data/images`),
/// a JPEG with EXIF data, and PNGs of every kind, each appended as it is,
/// downsampled (decoded and encoded again) and kept whole.
#[cfg(feature = "append")]
#[test]
fn damaged_images() {
    use pdfrs::append::{AppendOptions, Source};
    let base = text_document(&["BT /F1 12 Tf 72 720 Td (Base) Tj ET"]).build();
    // A small decoding limit keeps damaged dimensions cheap.
    let doc = Document::parse_with(&base, ParseOptions::default().with_max_decoded_stream_size(1 << 22)).unwrap();
    let options = [
        AppendOptions::default(),
        AppendOptions::default().with_max_image_dpi(Some(10)),
        AppendOptions::default().with_max_image_dpi(None),
    ];
    let images = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/images");
    let mut seeds: Vec<Vec<u8>> = ["rgb.jpg", "gray.jpg", "cmyk.jpg"]
        .iter()
        .map(|n| std::fs::read(images.join(n)).unwrap())
        .collect();
    // EXIF (orientation 6, 300 dpi) spliced after SOI.
    let mut exif = b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x03".to_vec();
    exif.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
    exif.extend_from_slice(&[0x01, 0x1A, 0, 5, 0, 0, 0, 1, 0, 0, 0, 50]);
    exif.extend_from_slice(&[0x01, 0x28, 0, 3, 0, 0, 0, 1, 0, 2, 0, 0]);
    exif.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 0x2C, 0, 0, 0, 1]);
    let mut with_exif = vec![0xFF, 0xD8, 0xFF, 0xE1];
    with_exif.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    with_exif.extend_from_slice(&exif);
    with_exif.extend_from_slice(&seeds[0][2..]);
    seeds.push(with_exif);
    let png = |w: u32, h: u32, depth: u8, color: u8, interlace: u8, raw: &[u8], extra: &[(&[u8; 4], &[u8])]| {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8; 4], body: &[u8]| {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out.extend_from_slice(&[0; 4]);
        };
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[depth, color, 0, 0, interlace]);
        chunk(b"IHDR", &ihdr);
        for (kind, body) in extra {
            chunk(kind, body);
        }
        chunk(b"IDAT", &zlib(raw));
        chunk(b"IEND", &[]);
        out
    };
    let rgb_rows: Vec<u8> = (0..6u8)
        .flat_map(|y| [&[y % 5][..], &[y * 40; 24][..]].concat())
        .collect();
    seeds.push(png(
        8,
        6,
        8,
        2,
        0,
        &rgb_rows,
        &[(b"pHYs", &[0, 0, 0x2E, 0x23, 0, 0, 0x2E, 0x23, 1])],
    ));
    seeds.push(png(3, 3, 8, 0, 1, &[0, 1, 0, 3, 0, 7, 9, 0, 2, 0, 8, 0, 4, 5, 6], &[]));
    let rgba16: Vec<u8> = (0..4u8).flat_map(|y| [&[4][..], &[y * 9; 32][..]].concat()).collect();
    seeds.push(png(4, 4, 16, 6, 0, &rgba16, &[]));
    seeds.push(png(
        5,
        2,
        2,
        3,
        0,
        &[0, 0b0001_1011, 0b1100_0000, 1, 0b1110_0100, 0],
        &[
            (b"PLTE", &[255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9]),
            (b"tRNS", &[0, 128]),
        ],
    ));

    let check = |data: &[u8]| {
        for o in &options {
            if let Ok(updated) = pdfrs::append::append(&doc, &[Source::image(data)], o) {
                let reread = Document::parse(&updated).expect("appended output parses");
                assert!(!reread.is_repaired(), "appended output needs no repair");
            }
        }
    };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in &seeds {
        check(seed);
        for n in (0..seed.len()).step_by((seed.len() / 48).max(1)) {
            check(&seed[..n]);
        }
        for _ in 0..250 {
            let mut data = seed.clone();
            for _ in 0..1 + rng.below(6) {
                let i = rng.below(data.len());
                data[i] = rng.next() as u8;
            }
            check(&data);
        }
    }
}
