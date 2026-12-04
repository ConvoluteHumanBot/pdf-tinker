//! Filling interactive form fields (`form::fill`).

mod common;

use common::*;
use pdfrs::form::{self, AppearanceMode, FieldValue, FillOptions, FlattenOptions, FormField};
use pdfrs::sign::{DocMdpPermissions, SignOptions};
use pdfrs::{Document, Error};

fn viewer() -> FillOptions {
    FillOptions::default().with_appearances(AppearanceMode::NeedAppearances)
}

fn text(s: &str) -> FieldValue {
    FieldValue::Text(s.to_owned())
}

fn state(s: &str) -> FieldValue {
    FieldValue::State(s.to_owned())
}

fn choices(items: &[&str]) -> FieldValue {
    FieldValue::Choices(items.iter().map(|s| (*s).to_owned()).collect())
}

fn fill(pdf: &[u8], values: &[(&str, FieldValue)], options: &FillOptions) -> pdfrs::Result<Vec<u8>> {
    form::fill(&Document::parse(pdf).unwrap(), values, options)
}

fn field(pdf: &[u8], name: &str) -> FormField {
    let fields = Document::parse(pdf).unwrap().form_fields().unwrap();
    fields.into_iter().find(|f| f.name == name).unwrap()
}

/// The reason of a `FormField` error, or panics.
fn reason(result: pdfrs::Result<Vec<u8>>) -> &'static str {
    match result {
        Err(Error::FormField { reason, .. }) => reason,
        other => panic!("expected a FormField error, got {:?}", other.map(|v| v.len())),
    }
}

/// Object numbers written by the revision appended after `original`.
fn revision_objects(original: &[u8], updated: &[u8]) -> Vec<u32> {
    let appended = &updated[original.len()..];
    let mut numbers = Vec::new();
    let mut at = 0;
    while let Some(pos) = find_bytes(&appended[at..], b" 0 obj\n") {
        let end = at + pos;
        let start = appended[..end]
            .iter()
            .rposition(|b| !b.is_ascii_digit())
            .map_or(0, |p| p + 1);
        numbers.push(std::str::from_utf8(&appended[start..end]).unwrap().parse().unwrap());
        at = end + 1;
    }
    numbers
}

/// The object number of the (first) object whose `/T` is `t`.
fn id_with_t(pdf: &[u8], t: &[u8]) -> u32 {
    let doc = Document::parse(pdf).unwrap();
    (1..200)
        .find(|&n| {
            doc.resolve(pdfrs::ObjId::new(n, 0))
                .ok()
                .and_then(|o| {
                    o.as_dict()
                        .and_then(|d| d.get("T"))
                        .and_then(|t| t.as_string())
                        .map(<[u8]>::to_vec)
                })
                .as_deref()
                == Some(t)
        })
        .unwrap()
}

/// The dictionary whose `/T` is `t`, in the newest revision of `doc`.
fn dict_with_t<'a>(doc: &Document<'a>, t: &[u8]) -> pdfrs::Dict<'a> {
    let n = id_with_t(doc.data(), t);
    doc.resolve_dict(&pdfrs::Object::Reference(pdfrs::ObjId::new(n, 0)))
        .unwrap()
}

fn sign(pdf: &[u8], options: SignOptions) -> Vec<u8> {
    let doc = Document::parse(pdf).unwrap();
    let options = options.with_reserved_size(16);
    pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap()
}

#[test]
fn text_fields_with_need_appearances() {
    let pdf = sample_form(false);
    let out = fill(&pdf, &[("Name", text("Grace Hopper"))], &viewer()).unwrap();
    assert!(out.starts_with(&pdf), "the original bytes are kept");
    assert_eq!(field(&out, "Name").value, text("Grace Hopper"));
    let doc = Document::parse(&out).unwrap();
    let acroform = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert_eq!(acroform.get("NeedAppearances"), Some(&pdfrs::Object::Boolean(true)));
    // Only the field and, as the AcroForm is direct, the catalog.
    assert_eq!(revision_objects(&pdf, &out), [1, id_with_t(&pdf, b"Name")]);
    // Text extraction reads page content only: unchanged.
    assert_eq!(extract(&out), extract(&pdf));

    // Non-ASCII text, compressed input (xref stream).
    let pdf = sample_form(true);
    let out = fill(&pdf, &[("Name", text("Zoë Ωmega"))], &viewer()).unwrap();
    assert_eq!(field(&out, "Name").value, text("Zoë Ωmega"));
    assert!(Document::parse(&out).unwrap().form_fields().is_ok());
}

/// The decoded normal appearance of the widget whose `/T` is `t`, and its
/// stream dictionary.
fn appearance_of(pdf: &[u8], t: &[u8]) -> (String, pdfrs::Dict<'static>) {
    let doc = Document::parse(pdf).unwrap();
    let widget = dict_with_t(&doc, t);
    let ap = doc.resolve_dict(widget.get("AP").unwrap()).unwrap();
    let stream = doc.deref(ap.get("N").unwrap()).unwrap();
    let stream = stream.as_stream().unwrap();
    let content = String::from_utf8_lossy(&doc.decode_stream(stream).unwrap()).into_owned();
    (content, stream.dict.clone().into_owned())
}

#[test]
fn generated_text_appearances() {
    let pdf = sample_form(false);
    let out = fill(&pdf, &[("Name", text("Grace (Hopper)"))], &FillOptions::default()).unwrap();
    let (content, dict) = appearance_of(&out, b"Name");
    // Variable text, clipped, in the /DA font (/Helv: standard Helvetica,
    // the form has no /DR), with the automatic size of a 20 pt high field.
    assert!(content.contains("/Tx BMC\nq\n1 1 198 18 re W n\n"), "{content}");
    assert!(content.contains("/Helv 16.9213 Tf\n0 g\n"), "{content}");
    assert!(content.contains("(Grace \\(Hopper\\)) Tj"), "{content}");
    assert!(content.ends_with("ET\nQ\nEMC\n"), "{content}");
    let font = format!("{:?}", dict.get("Resources").unwrap());
    assert!(font.contains("Helvetica") && font.contains("WinAnsiEncoding"), "{font}");
    // No /NeedAppearances; the revision: the field (merged with its widget)
    // and its appearance stream.
    let doc = Document::parse(&out).unwrap();
    let acroform = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert!(acroform.get("NeedAppearances").is_none());
    let objects = revision_objects(&pdf, &out);
    assert_eq!(objects.len(), 2, "{objects:?}");
    assert!(objects.contains(&id_with_t(&pdf, b"Name")));
    // Page text is unchanged: appearances are annotations, not page content.
    assert_eq!(extract(&out), extract(&pdf));
}

#[test]
fn generated_layouts() {
    let pdf = sample_form(false);
    let out = fill(
        &pdf,
        &[
            ("address.street", text("1 Main Street\nApartment 2")),
            ("country", choices(&["IT"])),
            ("langs", choices(&["it"])),
        ],
        &FillOptions::default(),
    )
    .unwrap();
    // Multiline: two lines, the second lower by the leading.
    let (street, _) = appearance_of(&out, b"street");
    let lines: Vec<&str> = street.lines().filter(|l| l.ends_with(" Tj")).collect();
    assert_eq!(lines.len(), 2, "{street}");
    assert!(lines[0].contains("(1 Main Street)") && lines[1].contains("(Apartment 2)"));
    // Combo box: the selected item's displayed text.
    let (country, _) = appearance_of(&out, b"country");
    assert!(country.contains("(Italia) Tj"), "{country}");
    // List box: every item, the selected one highlighted.
    let (langs, _) = appearance_of(&out, b"langs");
    assert_eq!(langs.matches(" Tj").count(), 3, "{langs}");
    assert_eq!(langs.matches("0.6 0.75686 0.8549 rg").count(), 1, "{langs}");
}

#[test]
fn comb_password_border_and_rotation() {
    let mut b = text_document(&[""]);
    let comb = b.add("<< /FT /Tx /T (pin) /Ff 16777216 /MaxLen 4 /Rect [0 0 80 20] /DA (/Cour 10 Tf 0 0 1 rg) >>");
    let secret = b.add(
        "<< /FT /Tx /T (secret) /Ff 8192 /Rect [0 0 100 20] /MK << /BG [1] /BC [0 0 0] /R 90 >> \
         /BS << /W 2 /S /D >> >>",
    );
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{comb} 0 R {secret} 0 R] /DA (/Helv 0 Tf 0 g) >> >>"
        ),
    );
    let pdf = b.build();
    let out = fill(
        &pdf,
        &[("pin", text("1234")), ("secret", text("hunter2"))],
        &FillOptions::default(),
    )
    .unwrap();
    // Comb: one character per cell (Courier from /DA, its colour too).
    let (pin, dict) = appearance_of(&out, b"pin");
    assert_eq!(pin.matches(" Tj").count(), 4, "{pin}");
    assert!(pin.contains("/Cour 10 Tf\n0 0 1 rg\n"), "{pin}");
    assert!(format!("{:?}", dict.get("Resources").unwrap()).contains("Courier"));
    // Password: masked; background, dashed 2 pt border; turned by /MK /R.
    let (secret, dict) = appearance_of(&out, b"secret");
    assert!(
        secret.contains("(*******) Tj") && !secret.contains("hunter"),
        "{secret}"
    );
    assert!(
        secret.starts_with("1 g 0 0 20 100 re f\n0 0 0 RG 2 w\n[3] 0 d 1 1 18 98 re S"),
        "{secret}"
    );
    assert_eq!(
        dict.get("Matrix").unwrap(),
        &pdfrs::Object::Array([0, 1, -1, 0, 100, 0].map(pdfrs::Object::Integer).to_vec())
    );
}

#[test]
fn matching_appearance_boxes_are_kept() {
    use pdfrs::Object;
    // 200 x 20 widgets whose current appearance box is at the rectangle's
    // coordinates (a), at the origin (o), a placeholder (p); a 20 x 100
    // widget turned by /MK /R 90 whose matrix has no translation (r).
    let mut b = text_document(&[""]);
    let at_rect = b.add_stream("/Type /XObject /Subtype /Form /BBox [100 700 300 720]", b"");
    let at_origin = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 200 20]", b"");
    let placeholder = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1]", b"");
    let turned = b.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Matrix [0 1 -1 0 0 0]",
        b"",
    );
    let a = b.add(&format!(
        "<< /FT /Tx /T (a) /Rect [100 700 300 720] /AP << /N {at_rect} 0 R >> >>"
    ));
    let o = b.add(&format!(
        "<< /FT /Tx /T (o) /Rect [100 650 300 670] /AP << /N {at_origin} 0 R >> >>"
    ));
    let p = b.add(&format!(
        "<< /FT /Tx /T (p) /Rect [100 600 300 620] /AP << /N {placeholder} 0 R >> >>"
    ));
    let r = b.add(&format!(
        "<< /FT /Tx /T (r) /Rect [100 400 120 500] /MK << /R 90 >> /AP << /N {turned} 0 R >> >>"
    ));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{a} 0 R {o} 0 R {p} 0 R {r} 0 R] \
             /DA (/Helv 0 Tf 0 g) >> >>"
        ),
    );
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Annots [{a} 0 R {o} 0 R {p} 0 R {r} 0 R] >>"
        ),
    );
    let pdf = b.build();
    let values: Vec<(&str, FieldValue)> = ["a", "o", "p", "r"].iter().map(|t| (*t, text("Hi"))).collect();
    let out = fill(&pdf, &values, &FillOptions::default()).unwrap();
    let ints = |v: [i64; 4]| Object::Array(v.map(Object::Integer).to_vec());

    // Same size: the old box, the drawing moved into it.
    let (content, dict) = appearance_of(&out, b"a");
    assert_eq!(dict.get("BBox"), Some(&ints([100, 700, 300, 720])));
    assert!(dict.get("Matrix").is_none());
    assert!(content.starts_with("q 1 0 0 1 100 700 cm\n/Tx BMC\n"), "{content}");
    assert!(content.ends_with("EMC\nQ\n"), "{content}");
    let (content, dict) = appearance_of(&out, b"o");
    assert_eq!(dict.get("BBox"), Some(&ints([0, 0, 200, 20])));
    assert!(content.starts_with("/Tx BMC\n"), "{content}");
    // Another size: the widget's.
    let (content, dict) = appearance_of(&out, b"p");
    assert_eq!(dict.get("BBox"), Some(&ints([0, 0, 200, 20])));
    assert!(content.starts_with("/Tx BMC\n"), "{content}");
    // Same orientation: the old matrix kept (its translation does not
    // matter, ISO 32000-1 12.5.5).
    let (_, dict) = appearance_of(&out, b"r");
    assert_eq!(
        dict.get("Matrix"),
        Some(&Object::Array([0, 1, -1, 0, 0, 0].map(Object::Integer).to_vec()))
    );

    // Drawn where a box at the origin draws it: flattened, the text of `a`
    // sits exactly 50 pt above that of `o`.
    let flat = form::flatten(&Document::parse(&out).unwrap(), &["a", "o"], &FlattenOptions::default()).unwrap();
    let found = Document::parse(&flat).unwrap().search("Hi").unwrap();
    assert_eq!(found.len(), 2);
    let (upper, lower) = match found[0].bbox.y0 > found[1].bbox.y0 {
        true => (found[0].bbox, found[1].bbox),
        false => (found[1].bbox, found[0].bbox),
    };
    assert!((upper.x0 - lower.x0).abs() < 1e-6, "{upper:?} {lower:?}");
    assert!((upper.y0 - lower.y0 - 50.0).abs() < 1e-6, "{upper:?} {lower:?}");
}

#[test]
fn text_that_does_not_fit_is_refused() {
    let pdf = sample_form(false);
    let generate = FillOptions::default();
    // Too wide for one line even at 4 points.
    let long = "W".repeat(200);
    assert_eq!(
        reason(fill(&pdf, &[("address.city", text(&long))], &generate)),
        "the text does not fit in the field"
    );
    // Too many lines for the multiline field even at 4 points.
    let lines = ["line"; 12].join("\n");
    assert_eq!(
        reason(fill(&pdf, &[("address.street", text(&lines))], &generate)),
        "the text does not fit in the field"
    );
    // Nothing is laid out with NeedAppearances: the viewer decides.
    assert!(fill(&pdf, &[("address.city", text(&long))], &viewer()).is_ok());
    // A fixed /DA size taller than the field refuses any text.
    let mut b = text_document(&[""]);
    let small = b.add("<< /FT /Tx /T (small) /Rect [0 0 100 10] /DA (/Helv 10 Tf 0 g) >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{small} 0 R] >> >>"),
    );
    let pdf = b.build();
    assert_eq!(
        reason(fill(&pdf, &[("small", text("x"))], &generate)),
        "the text does not fit in the field"
    );
    assert!(fill(&pdf, &[("small", FieldValue::None)], &generate).is_ok());
}

#[test]
fn read_only_fields_need_the_option() {
    let mut b = text_document(&[""]);
    let own = b.add("<< /FT /Tx /T (own) /Ff 1 /Rect [0 0 100 20] /DA (/Helv 0 Tf 0 g) >>");
    let parent = b.reserve();
    let kid = b.add(&format!(
        "<< /T (kid) /Parent {parent} 0 R /Rect [0 30 100 50] /DA (/Helv 0 Tf 0 g) >>"
    ));
    b.set(parent, &format!("<< /FT /Tx /T (parent) /Ff 1 /Kids [{kid} 0 R] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{own} 0 R {parent} 0 R] >> >>"),
    );
    let pdf = b.build();
    let refused = "the field is read-only: set FillOptions::fill_read_only to fill it";
    // Refused by default, also when the flag is inherited.
    for name in ["own", "parent.kid"] {
        assert_eq!(
            reason(fill(&pdf, &[(name, text("A"))], &FillOptions::default())),
            refused
        );
        assert_eq!(reason(fill(&pdf, &[(name, text("A"))], &viewer())), refused);
    }
    let options = FillOptions::default().with_fill_read_only(true);
    let out = fill(&pdf, &[("own", text("A")), ("parent.kid", text("B"))], &options).unwrap();
    assert_eq!(field(&out, "own").value, FieldValue::Text("A".into()));
    assert_eq!(field(&out, "parent.kid").value, FieldValue::Text("B".into()));
}
/// A form declaring PDF/A-2b in its XMP metadata (only the declaration:
/// enough for pdfrs to apply PDF/A's rules).
fn pdfa_declared_form() -> Vec<u8> {
    let mut b = text_document(&[""]);
    let metadata = pdfa_metadata(&mut b);
    let name = b.add("<< /FT /Tx /T (name) /F 4 /Rect [100 700 300 720] /DA (/Helv 0 Tf 0 g) >>");
    let agree = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 12 12]", b"");
    let check = b.add(&format!(
        "<< /FT /Btn /T (agree) /F 4 /AS /Off /Rect [100 650 112 662] /AP << /N << /Yes {agree} 0 R /Off {agree} 0 R >> >> >>"
    ));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /Metadata {metadata} 0 R \
             /AcroForm << /Fields [{name} 0 R {check} 0 R] /DA (/Helv 0 Tf 0 g) >> >>"
        ),
    );
    b.build()
}

#[test]
fn pdfa_documents_need_embedded_fonts() {
    let pdf = pdfa_declared_form();
    // Standard Helvetica is not embedded: refused, not written.
    assert_eq!(
        reason(fill(&pdf, &[("name", text("AB"))], &FillOptions::default())),
        "PDF/A needs embedded fonts and the field's font is not: set a font (with_font)"
    );
    // With a caller font: embedded.
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let options = FillOptions::default().with_font(font);
    let out = fill(&pdf, &[("name", text("AB"))], &options).unwrap();
    let (content, _) = appearance_of(&out, b"name");
    assert!(content.contains("/PdfrsF0 "), "{content}");
    // /NeedAppearances is forbidden by PDF/A.
    let refused = fill(&pdf, &[("name", text("AB"))], &viewer());
    assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
    // Check boxes draw no text: no font needed, in either mode.
    for options in [FillOptions::default(), viewer()] {
        assert!(fill(&pdf, &[("agree", state("Yes"))], &options).is_ok());
    }
    // The same form without the declaration keeps standard Helvetica.
    let not_pdfa = {
        let mut b = text_document(&[""]);
        let name = b.add("<< /FT /Tx /T (name) /Rect [100 700 300 720] /DA (/Helv 0 Tf 0 g) >>");
        b.set(
            1,
            &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{name} 0 R] >> >>"),
        );
        b.build()
    };
    let out = fill(&not_pdfa, &[("name", text("AB"))], &FillOptions::default()).unwrap();
    let (content, _) = appearance_of(&out, b"name");
    assert!(content.contains("/Helv "), "{content}");
}

#[test]
fn pdfua_documents_need_embedded_fonts() {
    // PDF/UA (ISO 14289-1 7.21.4.1) requires embedded fonts like PDF/A.
    let mut b = text_document(&[""]);
    let metadata = pdfua_metadata(&mut b);
    let name = b.add("<< /FT /Tx /T (name) /TU (Name) /F 4 /Rect [100 700 300 720] /DA (/Helv 0 Tf 0 g) >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /Metadata {metadata} 0 R /AcroForm << /Fields [{name} 0 R] >> >>"),
    );
    let pdf = b.build();
    assert_eq!(
        reason(fill(&pdf, &[("name", text("AB"))], &FillOptions::default())),
        "PDF/UA needs embedded fonts and the field's font is not: set a font (with_font)"
    );
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let out = fill(
        &pdf,
        &[("name", text("AB"))],
        &FillOptions::default().with_font(font.clone()),
    )
    .unwrap();
    let (content, _) = appearance_of(&out, b"name");
    assert!(content.contains("/PdfrsF0 "), "{content}");
    // PDF/UA does not forbid /NeedAppearances (PDF/A does).
    assert!(fill(&pdf, &[("name", text("AB"))], &viewer()).is_ok());
    // Flattening generates stale appearances with the same rule.
    let filled = fill(&pdf, &[("name", text("AB"))], &viewer()).unwrap();
    let err = form::flatten(
        &Document::parse(&filled).unwrap(),
        &["name"],
        &FlattenOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, Error::FormField { reason, .. } if reason.contains("PDF/UA")),
        "{err:?}"
    );
    form::flatten(
        &Document::parse(&filled).unwrap(),
        &["name"],
        &FlattenOptions::default().with_font(font),
    )
    .unwrap();
}

#[test]
fn empty_text_needs_no_font() {
    // Clearing draws no text: no font is needed or written, in a PDF/A
    // document, with a caller font, or with no usable /DA font at all.
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let no_da = {
        let mut b = text_document(&[""]);
        let name = b.add("<< /FT /Tx /T (name) /V (old) /Rect [100 700 300 720] >>");
        b.set(
            1,
            &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{name} 0 R] >> >>"),
        );
        b.build()
    };
    for pdf in [pdfa_declared_form(), no_da] {
        for options in [FillOptions::default(), FillOptions::default().with_font(font.clone())] {
            let out = fill(&pdf, &[("name", FieldValue::None)], &options).unwrap();
            let (content, dict) = appearance_of(&out, b"name");
            assert!(!content.contains("Tf"), "{content}");
            let resources = dict.get("Resources").and_then(|r| r.as_dict()).unwrap();
            assert!(resources.get("Font").is_none());
            assert!(!out[pdf.len()..].windows(10).any(|w| w == b"/FontFile2"));
        }
    }
}
#[test]
fn caller_font_for_text_the_field_font_cannot_draw() {
    let pdf = sample_form(false);
    // Ω is not in WinAnsiEncoding: Helvetica cannot draw it.
    assert_eq!(
        reason(fill(&pdf, &[("Name", text("AB Ω"))], &FillOptions::default())),
        "the field's font cannot draw this text: set a font (with_font)"
    );
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let options = FillOptions::default().with_font(font.clone());
    let out = fill(
        &pdf,
        &[
            ("Name", text("AB Ω")),
            ("notes", text("Ä")),
            ("address.city", text("BA")),
        ],
        &options,
    )
    .unwrap();
    // Embedded once (one font program) for every field. With a caller font,
    // nothing is drawn with a font that is not embedded (PDF/A): the
    // standard Helvetica of /DA is not used even for text it could draw.
    let appended = &out[pdf.len()..];
    assert_eq!(appended.windows(10).filter(|w| w == b"/FontFile2").count(), 1);
    let (name, _) = appearance_of(&out, b"Name");
    assert!(name.contains("/PdfrsF0 ") && name.contains("<"), "{name}");
    let (city, _) = appearance_of(&out, b"city");
    assert!(city.contains("/PdfrsF0 ") && !city.contains("/Helv"), "{city}");
    // An embedded /DR font that can draw the text is still the field's own.
    let mut b = text_document(&[""]);
    let program = b.add_stream("/Length1 4", b"\0\x01\0\0");
    let descriptor = b.add(&format!(
        "<< /Type /FontDescriptor /FontName /Embedded /Flags 32 /Ascent 700 /Descent -200 /FontFile2 {program} 0 R >>"
    ));
    let dr_font = b.add(&format!(
        "<< /Type /Font /Subtype /TrueType /BaseFont /Embedded /Encoding /WinAnsiEncoding /FirstChar 65 \
         /Widths [500 500] /FontDescriptor {descriptor} 0 R >>"
    ));
    let own = b.add("<< /FT /Tx /T (own) /Rect [0 0 100 20] /DA (/Emb 0 Tf 0 g) >>");
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{own} 0 R] /DR << /Font << /Emb {dr_font} 0 R >> >> >> >>"
        ),
    );
    let pdf_dr = b.build();
    let out = fill(&pdf_dr, &[("own", text("AB"))], &options).unwrap();
    let (own, _) = appearance_of(&out, b"own");
    assert!(own.contains("/Emb ") && own.contains("(AB) Tj"), "{own}");
    assert!(!out[pdf_dr.len()..].windows(10).any(|w| w == b"/FontFile2"));
    // A character the caller's font lacks either.
    let missing = fill(&pdf, &[("Name", text("Ωx€"))], &options.clone().with_font(font));
    assert!(matches!(missing, Err(Error::MissingGlyph(_))), "{missing:?}");
}
#[test]
fn text_constraints() {
    let pdf = sample_form(false);
    let long = "x".repeat(21);
    assert_eq!(
        reason(fill(&pdf, &[("Name", text(&long))], &viewer())),
        "the text is longer than the field's /MaxLen"
    );
    // MaxLen counts characters, not bytes.
    assert!(fill(&pdf, &[("Name", text(&"è".repeat(20)))], &viewer()).is_ok());
    assert_eq!(
        reason(fill(&pdf, &[("Name", text("a\nb"))], &viewer())),
        "line breaks in a single-line text field"
    );
    // address.street inherits Multiline from its parent.
    let out = fill(&pdf, &[("address.street", text("a\nb"))], &viewer()).unwrap();
    assert_eq!(field(&out, "address.street").value, text("a\nb"));
    // ... and only it changes: its sibling still inherits the parent's flags.
    assert_eq!(field(&out, "address.city").value, text("Torino"));
    assert_eq!(
        reason(fill(&pdf, &[("Name", state("Yes"))], &viewer())),
        "a text field takes FieldValue::Text"
    );
}

#[test]
fn clearing_values() {
    let pdf = sample_form(false);
    // Own value: removed. Inherited value: overridden with an empty one, or
    // the parent's would show through.
    let out = fill(
        &pdf,
        &[("Name", FieldValue::None), ("address.street", FieldValue::None)],
        &viewer(),
    )
    .unwrap();
    assert_eq!(field(&out, "Name").value, FieldValue::None);
    assert_eq!(field(&out, "address.street").value, text(""));
}

#[test]
fn check_boxes() {
    let pdf = sample_form(false);
    let out = fill(&pdf, &[("agree", state("Off"))], &viewer()).unwrap();
    let agree = field(&out, "agree");
    assert_eq!(agree.value, state("Off"));
    assert_eq!(agree.widgets[0].state.as_deref(), Some("Off"));
    let back = fill(&out, &[("agree", state("Yes"))], &viewer()).unwrap();
    assert_eq!(field(&back, "agree").widgets[0].state.as_deref(), Some("Yes"));
    // None turns it off.
    let none = fill(&pdf, &[("agree", FieldValue::None)], &viewer()).unwrap();
    assert_eq!(field(&none, "agree").value, state("Off"));
    assert_eq!(
        reason(fill(&pdf, &[("agree", state("On"))], &viewer())),
        "not one of the field's on states or export values"
    );
    // Setting the state it already has rewrites the field, not the widget
    // (merged here, so one object either way).
    let same = fill(&pdf, &[("agree", state("Yes"))], &FillOptions::default()).unwrap();
    assert_eq!(revision_objects(&pdf, &same).len(), 1);
}

#[test]
fn radio_buttons() {
    let pdf = sample_form(false);
    let out = fill(&pdf, &[("color", state("Red"))], &FillOptions::default()).unwrap();
    let color = field(&out, "color");
    assert_eq!(color.value, state("Red"));
    let states: Vec<_> = color.widgets.iter().map(|w| w.state.as_deref()).collect();
    assert_eq!(states, [Some("Red"), Some("Off")]);
    // The field and both widgets (each changes its /AS); nothing else.
    assert_eq!(revision_objects(&pdf, &out).len(), 3);
    // NoToggleToOff: one button stays on.
    assert_eq!(
        reason(fill(&pdf, &[("color", state("Off"))], &viewer())),
        "radio buttons with NoToggleToOff cannot be turned off"
    );
}

#[test]
fn export_values_select_buttons_by_position() {
    // PDF 1.4 /Opt: widget i has export value Opt[i]; its state names are
    // indices.
    let mut b = text_document(&[""]);
    let ap = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1]", b"");
    let radio = b.reserve();
    let w0 = b.add(&format!(
        "<< /Subtype /Widget /Parent {radio} 0 R /AS /0 /Rect [0 0 9 9] /AP << /N << /0 {ap} 0 R /Off {ap} 0 R >> >> >>"
    ));
    let w1 = b.add(&format!(
        "<< /Subtype /Widget /Parent {radio} 0 R /AS /Off /Rect [9 0 18 9] /AP << /N << /1 {ap} 0 R /Off {ap} 0 R >> >> >>"
    ));
    b.set(
        radio,
        &format!("<< /FT /Btn /Ff 32768 /T (size) /V /0 /Opt [(small) (large)] /Kids [{w0} 0 R {w1} 0 R] >>"),
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{radio} 0 R] >> >>"),
    );
    let pdf = b.build();
    let out = fill(&pdf, &[("size", state("large"))], &FillOptions::default()).unwrap();
    let size = field(&out, "size");
    assert_eq!(size.value, state("1"));
    let states: Vec<_> = size.widgets.iter().map(|w| w.state.as_deref()).collect();
    assert_eq!(states, [Some("Off"), Some("1")]);
}

#[test]
fn choice_fields() {
    let pdf = sample_form(false);
    // A displayed text selects its export value.
    let out = fill(&pdf, &[("country", text("FR"))], &viewer()).unwrap();
    assert_eq!(field(&out, "country").value, choices(&["FR"]));
    let out = fill(&pdf, &[("country", choices(&["Italia"]))], &viewer()).unwrap();
    assert_eq!(field(&out, "country").value, choices(&["IT"]));
    // Editable combo box: any text.
    let out = fill(&pdf, &[("country", text("Elsewhere"))], &viewer()).unwrap();
    assert_eq!(field(&out, "country").value, choices(&["Elsewhere"]));
    assert_eq!(
        reason(fill(&pdf, &[("country", choices(&["IT", "FR"]))], &viewer())),
        "several values for a field without MultiSelect"
    );

    // Multi-select list box: /V array, /I sorted indices.
    let out = fill(&pdf, &[("langs", choices(&["de", "en"]))], &viewer()).unwrap();
    assert_eq!(field(&out, "langs").value, choices(&["de", "en"]));
    let doc = Document::parse(&out).unwrap();
    let langs = dict_with_t(&doc, b"langs");
    let indices = langs.get("I").unwrap().as_array().unwrap().to_vec();
    assert_eq!(indices, [pdfrs::Object::Integer(0), pdfrs::Object::Integer(2)]);
    assert_eq!(
        reason(fill(&pdf, &[("langs", choices(&["fr"]))], &viewer())),
        "not one of the field's options"
    );
}

#[test]
fn refusals() {
    let pdf = sample_form(false);
    assert_eq!(
        reason(fill(&pdf, &[("nope", text("x"))], &viewer())),
        "no field with this name"
    );
    assert_eq!(
        reason(fill(&pdf, &[("Name", text("a")), ("Name", text("b"))], &viewer())),
        "given more than once"
    );
    assert_eq!(
        reason(fill(&pdf, &[("submit", text("x"))], &viewer())),
        "push buttons have no value"
    );
    assert_eq!(
        reason(fill(&pdf, &[("sig", FieldValue::Signed)], &viewer())),
        "signature fields are filled by signing"
    );
    // Errors name the field.
    let err = fill(&pdf, &[("nope", text("x"))], &viewer()).unwrap_err();
    assert_eq!(err.to_string(), "form field \"nope\": no field with this name");
    // XFA forms: see `xfa_forms`.
}

/// A hybrid form: AcroForm fields plus an XFA form. `catalog_extra` goes
/// in the catalog (e.g. `/NeedsRendering true` for a dynamic form).
fn xfa_form(catalog_extra: &str) -> Vec<u8> {
    let mut b = text_document(&[""]);
    let xfa = b.add_stream("", b"<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\"/>");
    let name = b.add("<< /FT /Tx /T (Name) /Rect [100 700 300 720] /DA (/Helv 0 Tf 0 g) >>");
    let acroform = b.add(&format!("<< /Fields [{name} 0 R] /XFA [(xdp:xdp) {xfa} 0 R] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm {acroform} 0 R {catalog_extra} >>"),
    );
    b.build()
}

fn acroform_of(pdf: &[u8]) -> pdfrs::Dict<'static> {
    let doc = Document::parse(pdf).unwrap();
    let catalog = doc.catalog().unwrap();
    doc.resolve_dict(catalog.get("AcroForm").unwrap()).unwrap().into_owned()
}

#[test]
fn xfa_forms() {
    let pdf = xfa_form("");
    let values = [("Name", text("Ada"))];
    // Refused by default, in both appearance modes.
    for options in [FillOptions::default(), viewer()] {
        assert!(matches!(fill(&pdf, &values, &options), Err(Error::Unsupported(_))));
    }
    // With the option the XFA form goes: the AcroForm is rewritten without
    // /XFA (once, also when /NeedAppearances is set); the catalog is not.
    for options in [FillOptions::default(), viewer()] {
        let need_appearances = options.appearances == AppearanceMode::NeedAppearances;
        let out = fill(&pdf, &values, &options.with_remove_xfa(true)).unwrap();
        let acroform = acroform_of(&out);
        assert!(acroform.get("XFA").is_none() && acroform.get("Fields").is_some());
        let need = acroform.get("NeedAppearances").and_then(pdfrs::Object::as_bool);
        assert_eq!(need, need_appearances.then_some(true));
        assert_eq!(field(&out, "Name").value, text("Ada"));
        let mut objects = revision_objects(&pdf, &out);
        assert!(!objects.contains(&1), "{objects:?}");
        let count = objects.len();
        objects.dedup();
        assert_eq!(objects.len(), count, "each object written once");
    }
    // Dynamic XFA forms are always refused.
    let dynamic = xfa_form("/NeedsRendering true");
    let removing = FillOptions::default().with_remove_xfa(true);
    assert!(matches!(fill(&dynamic, &values, &removing), Err(Error::Unsupported(_))));
    // Removing the XFA form is not a change a certification allows.
    let certified = sign(
        &pdf,
        SignOptions::default().with_certification(DocMdpPermissions::FillFormsAndSign),
    );
    assert!(matches!(
        fill(&certified, &values, &removing),
        Err(Error::NotPermitted(_))
    ));
    // An approval signature does not forbid it.
    let approved = sign(&pdf, SignOptions::default());
    assert!(fill(&approved, &values, &removing).is_ok());
}

/// Values compared in a normal form: an empty text, no choices and `Off`
/// are all "no value".
fn normal(value: &FieldValue) -> FieldValue {
    match value {
        FieldValue::Text(t) if t.is_empty() => FieldValue::None,
        FieldValue::Choices(c) if c.is_empty() => FieldValue::None,
        FieldValue::State(s) if s == "Off" => FieldValue::None,
        v => v.clone(),
    }
}

#[test]
fn reset_to_defaults() {
    let pdf = sample_form(false);
    let options = FillOptions::default();
    // Every field that can be filled gets its /DV, or no value (country has
    // /DV (FR); color is a NoToggleToOff radio without /DV: off, as in a
    // viewer). Push buttons and signature fields are left alone.
    let original = Document::parse(&pdf).unwrap();
    let before = original.form_fields().unwrap();
    let out = form::reset(&original, None, &options).unwrap();
    let doc = Document::parse(&out).unwrap();
    for (f, old) in doc.form_fields().unwrap().iter().zip(&before) {
        match f.field_type {
            form::FieldType::PushButton | form::FieldType::Signature => assert_eq!(f, old),
            _ => assert_eq!(normal(&f.value), normal(&f.default_value), "{}", f.name),
        }
    }
    let objects = revision_objects(&pdf, &out);
    assert!(!objects.contains(&id_with_t(&pdf, b"submit")) && !objects.contains(&id_with_t(&pdf, b"sig")));
    assert_eq!(field(&out, "country").value, choices(&["FR"]));
    assert_eq!(field(&out, "color").value, state("Off"));
    assert!(
        field(&out, "color")
            .widgets
            .iter()
            .all(|w| w.state.as_deref() == Some("Off"))
    );
    assert_eq!(extract(&out), extract(&pdf));
    // Nothing left to reset: the document comes back unchanged.
    assert_eq!(form::reset(&doc, None, &options).unwrap(), out);
    assert!(form::reset_appended(&doc, None, &options).unwrap().is_empty());

    // Named fields only; the others keep their values.
    let filled = fill(
        &pdf,
        &[("Name", text("Grace")), ("country", choices(&["IT"]))],
        &options,
    )
    .unwrap();
    let doc = Document::parse(&filled).unwrap();
    let out = form::reset(&doc, Some(&["country"]), &options).unwrap();
    assert_eq!(field(&out, "country").value, choices(&["FR"]));
    assert_eq!(field(&out, "Name").value, text("Grace"));
    assert_eq!(revision_objects(&filled, &out).len(), 2, "the field and its appearance");
    let appended = form::reset_appended(&doc, Some(&["country"]), &options).unwrap();
    assert_eq!([&filled[..], &appended[..]].concat(), out);
    // Named fields are checked like fill.
    for (name, expected) in [
        ("nope", "no field with this name"),
        ("submit", "push buttons have no value"),
        ("sig", "signature fields are filled by signing"),
    ] {
        assert_eq!(reason(form::reset(&doc, Some(&[name]), &options)), expected);
    }
    // fill itself still refuses to turn a NoToggleToOff radio off.
    assert!(fill(&pdf, &[("color", FieldValue::None)], &options).is_err());
}

#[test]
fn reset_skips_read_only_and_locked_fields() {
    let mut b = text_document(&[""]);
    let ro = b.add("<< /FT /Tx /T (ro) /Ff 1 /V (kept) /Rect [0 0 100 20] /DA (/Helv 0 Tf 0 g) >>");
    let rw = b.add("<< /FT /Tx /T (rw) /V (gone) /DV (back) /Rect [0 30 100 50] /DA (/Helv 0 Tf 0 g) >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{ro} 0 R {rw} 0 R] >> >>"),
    );
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    let out = form::reset(&doc, None, &FillOptions::default()).unwrap();
    assert_eq!(field(&out, "ro").value, text("kept"));
    assert_eq!(field(&out, "rw").value, text("back"));
    // Named: refused; with the option, reset.
    assert_eq!(
        reason(form::reset(&doc, Some(&["ro"]), &FillOptions::default())),
        "the field is read-only: set FillOptions::fill_read_only to fill it"
    );
    let all = FillOptions::default().with_fill_read_only(true);
    let out = form::reset(&doc, None, &all).unwrap();
    assert_eq!(normal(&field(&out, "ro").value), FieldValue::None);

    // Fields locked by a signature (FieldMDP) are left alone by a full reset.
    let mut b = text_document(&[""]);
    let locked = b.add("<< /FT /Tx /T (locked) /V (x) /Rect [0 0 100 20] /DA (/Helv 0 Tf 0 g) >>");
    let free = b.add("<< /FT /Tx /T (free) /V (y) /Rect [0 30 100 50] /DA (/Helv 0 Tf 0 g) >>");
    let sig_value = b.add(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /Contents <00> /ByteRange [0 1 2 3] \
         /Reference [<< /Type /SigRef /TransformMethod /FieldMDP \
         /TransformParams << /Type /TransformParams /Action /Include /Fields [(locked)] /V /1.2 >> >>] >>",
    );
    let signed = b.add(&format!(
        "<< /FT /Sig /T (signed) /V {sig_value} 0 R /Rect [0 0 0 0] >>"
    ));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{locked} 0 R {free} 0 R {signed} 0 R] /SigFlags 3 >> >>"
        ),
    );
    let pdf = b.build();
    let out = form::reset(&Document::parse(&pdf).unwrap(), None, &FillOptions::default()).unwrap();
    assert_eq!(field(&out, "locked").value, text("x"));
    assert_eq!(normal(&field(&out, "free").value), FieldValue::None);
}

#[test]
fn certified_documents() {
    let pdf = sample_form(false);
    // P = 2 allows form filling.
    let certified = sign(
        &pdf,
        SignOptions::default().with_certification(DocMdpPermissions::FillFormsAndSign),
    );
    let out = fill(&certified, &[("Name", text("x"))], &viewer()).unwrap();
    assert!(out.starts_with(&certified));
    let signatures = Document::parse(&out).unwrap().signatures().unwrap();
    let certification = signatures.iter().find(|s| s.signed).unwrap();
    assert_eq!(
        certification.coverage,
        pdfrs::sign::Coverage::Revision { end: certified.len() }
    );
    // P = 1 allows nothing.
    let locked = sign(
        &pdf,
        SignOptions::default().with_certification(DocMdpPermissions::NoChanges),
    );
    assert!(matches!(
        fill(&locked, &[("Name", text("x"))], &viewer()),
        Err(Error::NotPermitted(_))
    ));
}

#[test]
fn fields_locked_by_a_signature() {
    // A signed field whose FieldMDP lock includes `Name` and `address` (so
    // its descendants too), but not `agree`.
    let mut b = text_document(&[""]);
    let ap = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1]", b"");
    let name = b.add("<< /FT /Tx /T (Name) /Rect [0 0 9 9] >>");
    let address = b.reserve();
    let street = b.add(&format!("<< /T (street) /Parent {address} 0 R /Rect [0 0 9 9] >>"));
    b.set(address, &format!("<< /FT /Tx /T (address) /Kids [{street} 0 R] >>"));
    let agree = b.add(&format!(
        "<< /FT /Btn /T (agree) /V /Yes /AS /Yes /Rect [0 0 9 9] /AP << /N << /Yes {ap} 0 R /Off {ap} 0 R >> >> >>"
    ));
    let sig = b.add(
        "<< /Type /Sig /Reference [<< /Type /SigRef /TransformMethod /FieldMDP \
         /TransformParams << /Type /TransformParams /Action /Include /Fields [(Name) (address)] /V /1.2 >> >>] >>",
    );
    let lock = b.add(&format!("<< /FT /Sig /T (lock) /V {sig} 0 R /Rect [0 0 0 0] >>"));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{name} 0 R {address} 0 R {agree} 0 R {lock} 0 R] >> >>"
        ),
    );
    let locked = b.build();
    for name in ["Name", "address.street"] {
        assert!(
            matches!(
                fill(&locked, &[(name, text("x"))], &viewer()),
                Err(Error::NotPermitted(_))
            ),
            "{name}"
        );
    }
    assert!(fill(&locked, &[("agree", state("Off"))], &viewer()).is_ok());
}
#[test]
fn appended_revision_only() {
    let pdf = sample_form(true);
    let doc = Document::parse(&pdf).unwrap();
    let whole = form::fill(&doc, &[("agree", state("Off"))], &FillOptions::default()).unwrap();
    let appended = form::fill_appended(&doc, &[("agree", state("Off"))], &FillOptions::default()).unwrap();
    assert_eq!([&pdf[..], &appended[..]].concat(), whole);
}

#[test]
fn corpus_documents_can_be_filled() {
    // Every text field and check box of every corpus document (private ones
    // included), with generated appearances: the result parses, keeps the original bytes, reads back the
    // new values, and extracts the same text. Values are never printed.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut pdfs = [dir.clone(), dir.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect::<Vec<_>>();
    pdfs.sort();
    let (mut filled, mut too_small, mut reset) = (0, 0, 0);
    for (n, path) in pdfs.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        let doc = Document::parse(&data).unwrap();
        // A full reset: same invariants (values are never printed).
        match form::reset(&doc, None, &FillOptions::default()) {
            Ok(out) => {
                assert!(out.starts_with(&data), "document {n}");
                let reread = Document::parse(&out).unwrap();
                assert!(!reread.is_repaired(), "document {n}");
                assert_eq!(
                    reread.extract_text().unwrap(),
                    doc.extract_text().unwrap(),
                    "document {n}"
                );
                reset += 1;
            }
            Err(Error::NotPermitted(_)) => {}
            Err(Error::FormField {
                reason: "the text does not fit in the field",
                ..
            }) => {}
            Err(Error::FormField { reason, .. }) => panic!("document {n}: reset: {reason}"),
            Err(e) => panic!("document {n}: reset: {e}"),
        }
        let values: Vec<(String, FieldValue)> = doc
            .form_fields()
            .unwrap()
            .into_iter()
            .filter_map(|f| match f.field_type {
                pdfrs::form::FieldType::Text if f.max_len != Some(0) => Some((f.name, text("x"))),
                pdfrs::form::FieldType::CheckBox => Some((f.name, state("Off"))),
                _ => None,
            })
            .collect();
        if values.is_empty() {
            continue;
        }
        let mut seen = std::collections::HashSet::new();
        let values: Vec<(&str, FieldValue)> = values
            .iter()
            .filter(|(n, _)| seen.insert(n.clone()))
            .map(|(n, v)| (n.as_str(), v.clone()))
            .collect();
        let out = match form::fill(&doc, &values, &FillOptions::default()) {
            Ok(out) => out,
            // Signed documents may lock fields (FieldMDP) or forbid changes.
            Err(Error::NotPermitted(_)) => {
                eprintln!("document {n}: filling not permitted");
                continue;
            }
            // A fixed /DA size taller than the field: refused, like text that
            // does not fit a visible signature (the form's design, not ours).
            Err(Error::FormField {
                reason: "the text does not fit in the field",
                ..
            }) => {
                eprintln!("document {n}: a field is too small for its font");
                too_small += 1;
                continue;
            }
            // The reason only: field names of private documents are not printed.
            Err(Error::FormField { reason, .. }) => panic!("document {n}: {reason}"),
            Err(e) => panic!("document {n}: {e}"),
        };
        assert!(out.starts_with(&data), "document {n}");
        let reread = Document::parse(&out).unwrap();
        assert!(!reread.is_repaired(), "document {n}");
        let after = reread.form_fields().unwrap();
        for (name, value) in &values {
            let field = after.iter().find(|f| f.name == *name).unwrap();
            assert_eq!(&field.value, value, "document {n}");
        }
        assert_eq!(
            reread.extract_text().unwrap(),
            doc.extract_text().unwrap(),
            "document {n}"
        );
        filled += values.len();
    }
    eprintln!(
        "filled {filled} corpus fields; {too_small} document(s) refused (a field too small for its font); {reset} documents reset"
    );
}

/// With `PDFRS_FORMS_OUT=<dir>`, writes filled samples for external checks
/// (pypdf, PyMuPDF, MuPDF rendering): `original.pdf` (`sample_form` as is),
/// `generated.pdf` (filled, generated appearances), `filled.pdf` (every field type of `sample_form`
/// filled, `/NeedAppearances`) and `certified_filled.pdf`.
#[test]
fn write_samples() {
    let Some(dir) = std::env::var_os("PDFRS_FORMS_OUT").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let values = [
        ("Name", text("Grace Hopper")),
        ("address.street", text("1 Main St\nApt 2")),
        ("address.city", text("Zürich")),
        ("agree", state("Off")),
        ("color", state("Red")),
        ("country", choices(&["FR"])),
        ("langs", choices(&["it", "de"])),
        ("notes", text("Ωmega")),
    ];
    let pdf = sample_form(false);
    std::fs::write(dir.join("original.pdf"), &pdf).unwrap();
    // Ω needs a caller font; the synthetic test font has only a few glyphs.
    let mut generated_values = values.clone();
    generated_values[7].1 = text("AB ΩÄ");
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let generated = fill(&pdf, &generated_values, &FillOptions::default().with_font(font)).unwrap();
    std::fs::write(dir.join("generated.pdf"), generated).unwrap();
    std::fs::write(dir.join("filled.pdf"), fill(&pdf, &values, &viewer()).unwrap()).unwrap();
    let certified = sign(
        &pdf,
        SignOptions::default().with_certification(DocMdpPermissions::FillFormsAndSign),
    );
    let filled = fill(&certified, &values, &viewer()).unwrap();
    std::fs::write(dir.join("certified_filled.pdf"), filled).unwrap();
}
