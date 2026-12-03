//! Reading interactive form fields (`Document::form_fields`).

mod common;

use common::*;
use pdfrs::Document;
use pdfrs::Rect;
use pdfrs::form::{ChoiceOption, FieldFlags, FieldType, FieldValue, FormField};

fn fields(pdf: &[u8]) -> Vec<FormField> {
    Document::parse(pdf).unwrap().form_fields().unwrap()
}

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn option(export: &str, display: &str) -> (String, String) {
    (export.to_owned(), display.to_owned())
}

fn pairs(options: &[ChoiceOption]) -> Vec<(String, String)> {
    options.iter().map(|o| (o.export.clone(), o.display.clone())).collect()
}

#[test]
fn no_form_no_fields() {
    assert!(fields(&single_page("BT /F1 12 Tf (x) Tj ET")).is_empty());
}

#[test]
fn every_field_type() {
    for compressed in [false, true] {
        let all = fields(&sample_form(compressed));
        let names: Vec<&str> = all.iter().map(|f| f.name.as_str()).collect();
        // Field-tree order; unknown and missing types skipped; the field
        // listing itself as a kid neither loops nor appears.
        assert_eq!(
            names,
            [
                "address.street",
                "address.city",
                "Name",
                "agree",
                "color",
                "country",
                "langs",
                "submit",
                "sig",
                "notes"
            ]
        );
        let get = |name: &str| all.iter().find(|f| f.name == name).unwrap();

        let name = get("Name");
        assert_eq!(name.field_type, FieldType::Text);
        assert_eq!(name.value, FieldValue::Text("Ada Lovelace".into()));
        assert_eq!(name.default_value, FieldValue::Text(String::new()));
        assert_eq!(name.alternate_name.as_deref(), Some("Full name"));
        assert_eq!(name.max_len, Some(20));
        assert_eq!(name.flags, FieldFlags::default());
        assert!(name.options.is_empty());
        assert_eq!(name.widgets.len(), 1);
        assert_eq!(name.widgets[0].page, Some(0));
        assert_eq!(name.widgets[0].rect, Some(Rect::new(100.0, 700.0, 300.0, 720.0)));
        assert_eq!((&name.widgets[0].on_state, &name.widgets[0].state), (&None, &None));

        // Type, flags and value inherited from the parent; the child's own
        // entries win.
        let street = get("address.street");
        assert_eq!(street.field_type, FieldType::Text);
        assert!(street.flags.contains(FieldFlags::MULTILINE));
        assert_eq!(street.value, FieldValue::Text("Via Roma 1".into()));
        let city = get("address.city");
        assert!(!city.flags.contains(FieldFlags::MULTILINE));
        assert_eq!(city.value, FieldValue::Text("Torino".into()));
        assert_eq!(city.max_len, None);

        // A widget without /P is placed through the pages' /Annots.
        let agree = get("agree");
        assert_eq!(agree.field_type, FieldType::CheckBox);
        assert_eq!(agree.value, FieldValue::State("Yes".into()));
        assert_eq!(agree.default_value, FieldValue::None);
        assert_eq!(agree.widgets[0].page, Some(1));
        assert_eq!(agree.widgets[0].on_state.as_deref(), Some("Yes"));
        assert_eq!(agree.widgets[0].state.as_deref(), Some("Yes"));

        let color = get("color");
        assert_eq!(color.field_type, FieldType::RadioButton);
        assert!(color.flags.contains(FieldFlags::RADIO) && color.flags.contains(FieldFlags::NO_TOGGLE_TO_OFF));
        assert_eq!(color.flags.bits(), 49152);
        assert_eq!(color.value, FieldValue::State("Blue".into()));
        let states: Vec<_> = color
            .widgets
            .iter()
            .map(|w| (w.on_state.as_deref(), w.state.as_deref(), w.page))
            .collect();
        assert_eq!(
            states,
            [
                (Some("Red"), Some("Off"), Some(0)),
                (Some("Blue"), Some("Blue"), Some(0))
            ]
        );

        let country = get("country");
        assert_eq!(country.field_type, FieldType::ComboBox);
        assert!(country.flags.contains(FieldFlags::EDIT));
        assert_eq!(pairs(&country.options), [option("IT", "Italia"), option("FR", "FR")]);
        assert_eq!(country.value, FieldValue::Choices(texts(&["IT"])));
        assert_eq!(country.default_value, FieldValue::Choices(texts(&["FR"])));

        let langs = get("langs");
        assert_eq!(langs.field_type, FieldType::ListBox);
        assert!(langs.flags.contains(FieldFlags::MULTI_SELECT));
        assert_eq!(langs.options.len(), 3);
        assert_eq!(langs.value, FieldValue::Choices(texts(&["en", "de"])));

        // Push buttons have no value, whatever /V holds.
        let submit = get("submit");
        assert_eq!(submit.field_type, FieldType::PushButton);
        assert_eq!(submit.value, FieldValue::None);

        let sig = get("sig");
        assert_eq!(sig.field_type, FieldType::Signature);
        assert_eq!(sig.value, FieldValue::None);
        assert_eq!(sig.widgets[0].rect, Some(Rect::new(0.0, 0.0, 0.0, 0.0)));

        // A text value stored as a (compressed) stream.
        let notes = get("notes");
        assert_eq!(notes.value, FieldValue::Text("Line 1\nLine 2".into()));
        assert_eq!(notes.widgets[0].page, Some(1));
    }
}

#[test]
fn signed_signature_fields_read_as_signed() {
    let pdf = document_with_empty_signature_fields(&[("Signature1", [50.0, 50.0, 250.0, 110.0], "")], false);
    let doc = Document::parse(&pdf).unwrap();
    let options = pdfrs::sign::SignOptions::default()
        .with_create_field(false)
        .with_field_name("Signature1")
        .with_reserved_size(16);
    let signed = pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap();
    let before = &fields(&pdf)[0];
    let after = &fields(&signed)[0];
    assert_eq!(
        (before.field_type, &before.value),
        (FieldType::Signature, &FieldValue::None)
    );
    assert_eq!(after.value, FieldValue::Signed);
}

#[test]
fn unicode_names_and_values() {
    // UTF-16BE text strings and a UTF-8 state name.
    let mut b = text_document(&[""]);
    let field = b.add("<< /FT /Tx /T <FEFF00430069007400740061> /V <FEFF004300690074007400E0> /Rect [0 0 10 10] >>");
    let check = b.add("<< /FT /Btn /T (c) /V /S#C3#AC /AP << /N << /S#C3#AC 9 0 R /Off 9 0 R >> >> >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field} 0 R {check} 0 R] >> >>"),
    );
    let all = fields(&b.build());
    assert_eq!(all[0].name, "Citta");
    assert_eq!(all[0].value, FieldValue::Text("Citt\u{e0}".into()));
    assert_eq!(all[1].value, FieldValue::State("S\u{ec}".into()));
    assert_eq!(all[1].widgets[0].on_state.as_deref(), Some("S\u{ec}"));
}

/// Every corpus document (private ones included) reads without error.
///
/// With `PDFRS_FORMS_OUT=<dir>`, writes for each document `<n>.tsv` (one
/// field per line: name, type, value) for a comparison with other readers.
/// The files may hold personal data from private documents: keep them
/// local, compare them by script, and report only counts.
#[test]
fn corpus_form_fields_read() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut pdfs: Vec<_> = [dir.clone(), dir.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect();
    pdfs.sort();
    let out = std::env::var_os("PDFRS_FORMS_OUT").map(std::path::PathBuf::from);
    for (n, path) in pdfs.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        let doc = Document::parse(&data).unwrap();
        let fields = doc.form_fields().unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if let Some(out) = &out {
            let mut tsv = format!("# {}\n", path.file_name().unwrap().to_string_lossy());
            for f in &fields {
                let value = match &f.value {
                    FieldValue::None => String::new(),
                    FieldValue::Text(s) | FieldValue::State(s) => s.clone(),
                    FieldValue::Choices(c) => c.join("\u{1}"),
                    FieldValue::Signed => "<signed>".to_owned(),
                    _ => "<other>".to_owned(),
                };
                let escape = |s: &str| s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n");
                tsv.push_str(&format!(
                    "{}\t{:?}\t{}\t{}\t{}\n",
                    escape(&f.name),
                    f.field_type,
                    escape(&value),
                    f.flags.bits(),
                    f.widgets.len()
                ));
            }
            std::fs::create_dir_all(out).unwrap();
            std::fs::write(out.join(format!("{n:02}.tsv")), tsv).unwrap();
        }
    }
}

#[test]
fn form_values_are_never_extracted_as_text() {
    // The form strategy is separate: filled values do not reach text
    // extraction (CLAUDE.md, "Text extraction scope").
    let text = extract(&sample_form(false));
    assert!(text.contains("Application form"));
    for value in ["Ada", "Torino", "Via Roma", "Line 1", "Italia"] {
        assert!(!text.contains(value), "{value}");
    }
}
