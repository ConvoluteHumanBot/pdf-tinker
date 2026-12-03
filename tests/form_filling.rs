//! Filling interactive form fields (`form::fill`).

mod common;

use common::*;
use pdfrs::form::{self, AppearanceMode, FieldValue, FillOptions, FormField};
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

#[test]
fn generated_appearances_are_not_implemented_yet() {
    let pdf = sample_form(false);
    let result = fill(&pdf, &[("Name", text("x"))], &FillOptions::default());
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    // Buttons need no new appearance: fine in the default mode, and
    // /NeedAppearances is not set.
    let out = fill(&pdf, &[("agree", state("Off"))], &FillOptions::default()).unwrap();
    let doc = Document::parse(&out).unwrap();
    let acroform = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert!(acroform.get("NeedAppearances").is_none());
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

    // XFA forms.
    let mut b = text_document(&[""]);
    let name = b.add("<< /FT /Tx /T (Name) /Rect [0 0 9 9] >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{name} 0 R] /XFA [(template) 9 0 R] >> >>"),
    );
    assert!(matches!(
        fill(&b.build(), &[("Name", text("x"))], &viewer()),
        Err(Error::Unsupported(_))
    ));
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
    // included): the result parses, keeps the original bytes, reads back the
    // new values, and extracts the same text. Values are never printed.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let pdfs = [dir.clone(), dir.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect::<Vec<_>>();
    let mut filled = 0;
    for (n, path) in pdfs.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        let doc = Document::parse(&data).unwrap();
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
        let out = match form::fill(&doc, &values, &viewer()) {
            Ok(out) => out,
            // Signed documents may lock fields (FieldMDP) or forbid changes.
            Err(Error::NotPermitted(_)) => {
                eprintln!("document {n}: filling not permitted");
                continue;
            }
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
    eprintln!("filled {filled} corpus fields");
}

/// With `PDFRS_FORMS_OUT=<dir>`, writes filled samples for external checks
/// (pypdf, PyMuPDF): `original.pdf` (`sample_form` as is), `filled.pdf` (every field type of `sample_form`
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
    std::fs::write(dir.join("filled.pdf"), fill(&pdf, &values, &viewer()).unwrap()).unwrap();
    let certified = sign(
        &pdf,
        SignOptions::default().with_certification(DocMdpPermissions::FillFormsAndSign),
    );
    let filled = fill(&certified, &values, &viewer()).unwrap();
    std::fs::write(dir.join("certified_filled.pdf"), filled).unwrap();
}
