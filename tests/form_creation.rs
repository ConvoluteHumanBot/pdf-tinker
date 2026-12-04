//! Adding form fields (`form::add_fields`).

mod common;

use common::*;
use pdfrs::form::{
    self, AddOptions, Alignment, ButtonStyle, ChoiceOption, Color, FieldFlags, FieldType, FieldValue, FillOptions,
    FlattenOptions, FormField, NewField, NewWidget,
};
use pdfrs::sign::{DocMdpPermissions, SignOptions};
use pdfrs::{Dict, Document, Error, Object, Rect};

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
    Rect::new(x0, y0, x1, y1)
}

fn add(pdf: &[u8], fields: &[NewField]) -> pdfrs::Result<Vec<u8>> {
    form::add_fields(&Document::parse(pdf).unwrap(), fields, &AddOptions::default())
}

fn reason(result: pdfrs::Result<Vec<u8>>) -> &'static str {
    match result {
        Err(Error::FormField { reason, .. }) => reason,
        other => panic!("expected a form field error, got {:?}", other.map(|b| b.len())),
    }
}

fn fields(pdf: &[u8]) -> Vec<FormField> {
    Document::parse(pdf).unwrap().form_fields().unwrap()
}

fn find<'f>(fields: &'f [FormField], name: &str) -> &'f FormField {
    fields
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no field {name}"))
}

/// The dictionary of the object `obj` refers to.
fn dict<'a>(doc: &Document<'a>, obj: &Object<'a>) -> Dict<'a> {
    doc.resolve_dict(obj).unwrap()
}

/// The widget dictionaries of page `index`.
fn widgets<'a>(doc: &Document<'a>, index: usize) -> Vec<Dict<'a>> {
    let page = doc.page(index).unwrap();
    match doc.deref(page.dict().get("Annots").unwrap()).unwrap() {
        Object::Array(items) => items.iter().map(|w| dict(doc, w)).collect(),
        _ => panic!("no /Annots array"),
    }
}

fn widget_named<'a>(doc: &Document<'a>, index: usize, partial: &str) -> Dict<'a> {
    widgets(doc, index)
        .into_iter()
        .find(|w| {
            let own = w.get("T").cloned();
            let t = own.or_else(|| dict(doc, w.get("Parent")?).get("T").cloned());
            t.and_then(|t| t.as_string().map(<[u8]>::to_vec)).as_deref() == Some(partial.as_bytes())
        })
        .unwrap_or_else(|| panic!("no widget {partial}"))
}

fn normal_appearance<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Object<'a> {
    let ap = dict(doc, widget.get("AP").expect("widget has /AP"));
    doc.deref(ap.get("N").expect("/AP has /N")).unwrap()
}

fn stream_text<'a>(doc: &Document<'a>, obj: &Object<'a>) -> String {
    let Object::Stream(s) = doc.deref(obj).unwrap() else {
        panic!("not a stream")
    };
    String::from_utf8_lossy(&doc.decode_stream(&s).unwrap()).into_owned()
}

fn every_type() -> Vec<NewField> {
    vec![
        NewField::text("name", 0, rect(100.0, 700.0, 300.0, 720.0))
            .with_value(FieldValue::Text("Ada".into()))
            .with_tooltip("Full name")
            .with_border(Color::Gray(0.0), 1.0)
            .with_background(Color::Rgb(0.9, 0.9, 1.0)),
        NewField::text("notes", 0, rect(100.0, 600.0, 300.0, 680.0))
            .with_flags(FieldFlags::MULTILINE)
            .with_value(FieldValue::Text("one\ntwo".into()))
            .with_font_size(10.0)
            .with_alignment(Alignment::Center),
        NewField::text("code", 0, rect(100.0, 570.0, 200.0, 590.0))
            .with_flags(FieldFlags::COMB)
            .with_max_len(5)
            .with_value(FieldValue::Text("AB12".into())),
        NewField::check_box("agree", 0, rect(100.0, 540.0, 112.0, 552.0))
            .with_value(FieldValue::State("Yes".into()))
            .with_border(Color::Gray(0.0), 1.0),
        NewField::radio_buttons("color")
            .with_button(0, rect(100.0, 510.0, 112.0, 522.0), "Red")
            .with_button(0, rect(120.0, 510.0, 132.0, 522.0), "Blue")
            .with_value(FieldValue::State("Blue".into()))
            .with_default_value(FieldValue::State("Red".into())),
        NewField::combo_box(
            "country",
            0,
            rect(100.0, 470.0, 300.0, 490.0),
            [ChoiceOption::new("IT", "Italia"), ChoiceOption::new("FR", "FR")],
        )
        .with_value(FieldValue::Text("Italia".into())),
        NewField::list_box(
            "langs",
            1,
            rect(100.0, 400.0, 300.0, 450.0),
            ["en", "it", "de"].map(|s| ChoiceOption::new(s, s)),
        )
        .with_flags(FieldFlags::MULTI_SELECT)
        .with_value(FieldValue::Choices(vec!["de".into(), "en".into()])),
        NewField::signature("sig", 1, rect(100.0, 100.0, 300.0, 150.0)),
    ]
}

#[test]
fn adds_every_field_type() {
    for compressed in [false, true] {
        let b = text_document(&[
            "BT /F1 12 Tf 72 740 Td (Page one) Tj ET",
            "BT /F1 12 Tf 72 740 Td (Two) Tj ET",
        ]);
        let pdf = if compressed { b.build_compressed() } else { b.build() };
        let out = add(&pdf, &every_type()).unwrap();
        assert!(out.starts_with(&pdf));
        let doc = Document::parse(&out).unwrap();
        assert!(!doc.is_repaired());
        assert_eq!(extract(&out), extract(&pdf));

        let read = doc.form_fields().unwrap();
        let names: Vec<&str> = read.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["name", "notes", "code", "agree", "color", "country", "langs", "sig"]
        );
        let types: Vec<FieldType> = read.iter().map(|f| f.field_type).collect();
        assert_eq!(
            types,
            [
                FieldType::Text,
                FieldType::Text,
                FieldType::Text,
                FieldType::CheckBox,
                FieldType::RadioButton,
                FieldType::ComboBox,
                FieldType::ListBox,
                FieldType::Signature
            ]
        );
        let name = find(&read, "name");
        assert_eq!(name.value, FieldValue::Text("Ada".into()));
        assert_eq!(name.alternate_name.as_deref(), Some("Full name"));
        assert_eq!(name.widgets[0].page, Some(0));
        assert_eq!(name.widgets[0].rect, Some(rect(100.0, 700.0, 300.0, 720.0)));
        assert!(find(&read, "notes").flags.contains(FieldFlags::MULTILINE));
        assert_eq!(find(&read, "code").max_len, Some(5));
        let agree = find(&read, "agree");
        assert_eq!(agree.value, FieldValue::State("Yes".into()));
        assert_eq!(agree.widgets[0].on_state.as_deref(), Some("Yes"));
        assert_eq!(agree.widgets[0].state.as_deref(), Some("Yes"));
        let color = find(&read, "color");
        assert!(color.flags.contains(FieldFlags::RADIO) && color.flags.contains(FieldFlags::NO_TOGGLE_TO_OFF));
        assert_eq!(color.value, FieldValue::State("Blue".into()));
        assert_eq!(color.default_value, FieldValue::State("Red".into()));
        let states: Vec<(Option<&str>, Option<&str>)> = color
            .widgets
            .iter()
            .map(|w| (w.on_state.as_deref(), w.state.as_deref()))
            .collect();
        assert_eq!(states, [(Some("Red"), Some("Off")), (Some("Blue"), Some("Blue"))]);
        let country = find(&read, "country");
        assert_eq!(country.value, FieldValue::Choices(vec!["IT".into()]));
        assert_eq!(country.options[0], ChoiceOption::new("IT", "Italia"));
        assert_eq!(country.options[1], ChoiceOption::new("FR", "FR"));
        let langs = find(&read, "langs");
        // In the order given.
        assert_eq!(langs.value, FieldValue::Choices(vec!["de".into(), "en".into()]));
        assert_eq!(langs.widgets[0].page, Some(1));
        assert_eq!(find(&read, "sig").value, FieldValue::None);

        // Appearances.
        let name = widget_named(&doc, 0, "name");
        let ap = normal_appearance(&doc, &name);
        let text = stream_text(&doc, &ap);
        assert!(text.contains("(Ada) Tj"), "{text}");
        assert!(text.contains("re f"), "background: {text}");
        assert_eq!(name.get("DA").and_then(Object::as_string), Some(&b"/Helv 0 Tf 0 g"[..]));
        assert_eq!(name.get_i64("F"), Some(4));
        let notes = widget_named(&doc, 0, "notes");
        assert_eq!(notes.get_i64("Q"), Some(1));
        let notes_text = stream_text(&doc, &normal_appearance(&doc, &notes));
        assert!(notes_text.contains("(one) Tj") && notes_text.contains("(two) Tj"));
        assert!(notes_text.contains("/Helv 10 Tf"));
        // Buttons: an on and an off appearance, no font.
        let agree = widget_named(&doc, 0, "agree");
        let Object::Dictionary(states) = normal_appearance(&doc, &agree) else {
            panic!("check box /AP /N is not a dictionary")
        };
        let keys: Vec<&[u8]> = states.iter().map(|(k, _)| k.as_bytes()).collect();
        assert_eq!(keys, [&b"Yes"[..], b"Off"]);
        let on = stream_text(&doc, states.get("Yes").unwrap());
        assert!(on.contains(" l S"), "check mark: {on}");
        assert!(!on.contains("Tf"));
        let mk = dict(&doc, agree.get("MK").unwrap());
        assert_eq!(mk.get("CA").and_then(Object::as_string), Some(&b"4"[..]));
        // Radio buttons: kids of the field.
        let red = widget_named(&doc, 0, "color");
        assert!(red.get("T").is_none() && red.get("Parent").is_some());
        let mk = dict(&doc, red.get("MK").unwrap());
        assert_eq!(mk.get("CA").and_then(Object::as_string), Some(&b"l"[..]));
        // The empty signature field: background/border only.
        let sig = widget_named(&doc, 1, "sig");
        assert!(sig.get("V").is_none());
        assert!(stream_text(&doc, &normal_appearance(&doc, &sig)).is_empty());

        // The new AcroForm: indirect, with Helvetica and SignaturesExist.
        let catalog = doc.catalog().unwrap();
        assert!(matches!(catalog.get("AcroForm"), Some(Object::Reference(_))));
        let acroform = dict(&doc, catalog.get("AcroForm").unwrap());
        assert_eq!(acroform.get_i64("SigFlags"), Some(1));
        let dr = dict(&doc, acroform.get("DR").unwrap());
        let fonts = dict(&doc, dr.get("Font").unwrap());
        let helv = dict(&doc, fonts.get("Helv").unwrap());
        assert_eq!(helv.get_name("BaseFont"), Some(&b"Helvetica"[..]));
        assert_eq!(
            acroform.get("DA").and_then(Object::as_string),
            Some(&b"/Helv 0 Tf 0 g"[..])
        );
    }
}

#[test]
fn button_styles_and_rotation() {
    let mut b = text_document(&[""]);
    b.set(
        5,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 /Contents 4 0 R >>",
    );
    let pdf = b.build();
    let styles = [
        ButtonStyle::Check,
        ButtonStyle::Circle,
        ButtonStyle::Cross,
        ButtonStyle::Square,
        ButtonStyle::Diamond,
    ];
    let new: Vec<NewField> = styles
        .iter()
        .enumerate()
        .map(|(i, &style)| {
            let x = 100.0 + 30.0 * i as f64;
            NewField::check_box(format!("c{i}"), 0, rect(x, 100.0, x + 20.0, 120.0))
                .with_style(style)
                .with_text_color(Color::Cmyk(0.0, 0.0, 0.0, 1.0))
                .with_value(FieldValue::State("Yes".into()))
        })
        .chain([
            NewField::text("upright", 0, rect(300.0, 100.0, 320.0, 300.0)).with_value(FieldValue::Text("A".into())),
            NewField::text("turned", 0, rect(350.0, 100.0, 550.0, 120.0))
                .with_widget(NewWidget::new(0, rect(350.0, 150.0, 550.0, 170.0)).with_rotation(180)),
        ])
        .collect();
    let out = add(&pdf, &new).unwrap();
    let doc = Document::parse(&out).unwrap();
    let mut marks = Vec::new();
    for i in 0..styles.len() {
        let w = widget_named(&doc, 0, &format!("c{i}"));
        let Object::Dictionary(states) = normal_appearance(&doc, &w) else {
            panic!()
        };
        let on = stream_text(&doc, states.get("Yes").unwrap());
        assert!(on.contains("0 0 0 1 K") || on.contains("0 0 0 1 k"), "{on}");
        marks.push(on);
        // The page's /Rotate by default.
        let mk = dict(&doc, w.get("MK").unwrap());
        assert_eq!(mk.get_i64("R"), Some(90));
        let Object::Stream(s) = doc.deref(states.get("Yes").unwrap()).unwrap() else {
            panic!()
        };
        assert!(s.dict.get("Matrix").is_some());
    }
    let distinct: std::collections::HashSet<&String> = marks.iter().collect();
    assert_eq!(distinct.len(), styles.len());
    // A widget's own rotation; several widgets are kids of the field.
    let turned = find(&fields(&out), "turned").widgets.clone();
    assert_eq!(turned.len(), 2);
    let kids: Vec<Dict> = widgets(&doc, 0).into_iter().filter(|w| w.get("T").is_none()).collect();
    let rotations: Vec<Option<i64>> = kids
        .iter()
        .map(|w| dict(&doc, w.get("MK").unwrap()).get_i64("R"))
        .collect();
    assert_eq!(rotations, [Some(90), Some(180)]);
}

#[test]
fn names_and_parent_fields() {
    let pdf = sample_form(false);
    let out = add(
        &pdf,
        &[
            NewField::text("address.zip", 0, rect(100.0, 200.0, 200.0, 220.0)),
            NewField::text("person.first", 0, rect(100.0, 170.0, 200.0, 190.0)),
            NewField::text("person.last", 0, rect(100.0, 140.0, 200.0, 160.0)).with_value(FieldValue::Text("L".into())),
            NewField::check_box("person.extra.ok", 0, rect(100.0, 110.0, 112.0, 122.0)),
        ],
    )
    .unwrap();
    let doc = Document::parse(&out).unwrap();
    let read = doc.form_fields().unwrap();
    // Under the existing parent: its value is overridden by an empty one,
    // and its flags by the new field's.
    let zip = find(&read, "address.zip");
    assert_eq!(zip.value, FieldValue::Text(String::new()));
    assert!(!zip.flags.contains(FieldFlags::MULTILINE));
    assert_eq!(find(&read, "address.city").value, FieldValue::Text("Torino".into()));
    // New parents, shared by their new kids.
    assert_eq!(find(&read, "person.last").value, FieldValue::Text("L".into()));
    assert_eq!(find(&read, "person.first").field_type, FieldType::Text);
    assert_eq!(find(&read, "person.extra.ok").value, FieldValue::State("Off".into()));
    let catalog = doc.catalog().unwrap();
    let acroform = dict(&doc, catalog.get("AcroForm").unwrap());
    let Ok(Object::Array(top)) = doc.deref(acroform.get("Fields").unwrap()) else {
        panic!()
    };
    let top_names: Vec<String> = top
        .iter()
        .filter_map(|f| {
            let t = dict(&doc, f).get("T")?.as_string()?.to_vec();
            Some(String::from_utf8(t).unwrap())
        })
        .collect();
    assert_eq!(top_names.iter().filter(|n| *n == "person").count(), 1);
    assert!(!top_names.iter().any(|n| n == "address.zip" || n == "zip"));
    // The AcroForm keeps its /DA and gets /DR with Helvetica.
    assert!(acroform.get("DA").is_some());
    assert!(dict(&doc, acroform.get("DR").unwrap()).get("Font").is_some());

    // Names in use, or above or below one.
    let one = |name: &str| reason(add(&pdf, &[NewField::text(name, 0, rect(0.0, 0.0, 10.0, 10.0))]));
    assert_eq!(one("Name"), "the form has a field with this name");
    assert_eq!(one("address"), "a field below this name exists");
    assert_eq!(
        one("Name.first"),
        "a field above this name is a terminal field, not a parent"
    );
    assert_eq!(one("a..b"), "empty name, or an empty part between dots");
    assert_eq!(one(""), "empty name, or an empty part between dots");
    let two = |a: &str, b: &str| {
        reason(add(
            &pdf,
            &[
                NewField::text(a, 0, rect(0.0, 0.0, 10.0, 10.0)),
                NewField::text(b, 0, rect(0.0, 0.0, 10.0, 10.0)),
            ],
        ))
    };
    assert_eq!(two("x", "x"), "given more than once");
    assert_eq!(two("x", "x.y"), "a field below this name exists");
    assert_eq!(
        two("x.y", "x"),
        "a field above this name is a terminal field, not a parent"
    );
}

#[test]
fn refusals() {
    let pdf = text_document(&["", ""]).build();
    let r = rect(100.0, 100.0, 200.0, 120.0);
    let one = |field: NewField| reason(add(&pdf, &[field]));
    let mut push = NewField::text("p", 0, r);
    push.field_type = FieldType::PushButton;
    assert_eq!(one(push), "push buttons are not supported");
    assert_eq!(
        one(NewField::text("t", 0, r).with_flags(FieldFlags::RICH_TEXT)),
        "rich text fields are not supported"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_flags(FieldFlags::MULTI_SELECT)),
        "flags that do not apply to this field type"
    );
    assert_eq!(
        one(NewField::check_box("c", 0, r).with_flags(FieldFlags::MULTILINE)),
        "flags that do not apply to this field type"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_flags(FieldFlags::COMB)),
        "a comb field needs /MaxLen and cannot be multiline, password or file select"
    );
    assert_eq!(
        one(NewField::check_box("c", 0, r).with_max_len(3)),
        "only text fields have /MaxLen"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_value(FieldValue::Text("a\nb".into()))),
        "line breaks in a single-line text field"
    );
    assert_eq!(
        one(NewField::text("t", 0, r)
            .with_max_len(2)
            .with_value(FieldValue::Text("abc".into()))),
        "the text is longer than the field's /MaxLen"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_value(FieldValue::State("x".into()))),
        "a text field takes FieldValue::Text"
    );
    assert_eq!(
        one(NewField::combo_box("c", 0, r, [ChoiceOption::new("a", "a")]).with_value(FieldValue::Text("b".into()))),
        "not one of the field's options"
    );
    // An editable combo box takes any text.
    add(
        &pdf,
        &[NewField::combo_box("c", 0, r, [ChoiceOption::new("a", "a")])
            .with_flags(FieldFlags::EDIT)
            .with_value(FieldValue::Text("b".into()))],
    )
    .unwrap();
    assert_eq!(
        one(
            NewField::list_box("l", 0, r, ["a", "b"].map(|s| ChoiceOption::new(s, s)))
                .with_value(FieldValue::Choices(vec!["a".into(), "b".into()]))
        ),
        "several values for a field without MultiSelect"
    );
    assert_eq!(
        one(NewField::check_box("c", 0, r).with_value(FieldValue::State("On".into()))),
        "not one of the widgets' on states"
    );
    assert_eq!(
        one(NewField::check_box("c", 0, r).with_widget(NewWidget::new(0, r).with_on_state("Off"))),
        "an on state is empty or Off"
    );
    assert_eq!(
        one(NewField::radio_buttons("r")
            .with_button(0, r, "a")
            .with_button(0, r, "a")),
        "radio buttons with the same on state need FieldFlags::RADIOS_IN_UNISON"
    );
    // In unison, both turn on.
    let out = add(
        &pdf,
        &[NewField::radio_buttons("r")
            .with_flags(FieldFlags::RADIOS_IN_UNISON)
            .with_button(0, r, "a")
            .with_button(0, r, "a")
            .with_value(FieldValue::State("a".into()))],
    )
    .unwrap();
    let states: Vec<Option<String>> = find(&fields(&out), "r")
        .widgets
        .iter()
        .map(|w| w.state.clone())
        .collect();
    assert_eq!(states, [Some("a".into()), Some("a".into())]);
    assert_eq!(one(NewField::radio_buttons("r")), "the field has no widgets");
    assert_eq!(
        one(NewField::signature("s", 0, r).with_widget(NewWidget::new(0, r))),
        "a new signature field has one widget"
    );
    assert_eq!(
        one(NewField::signature("s", 0, r).with_value(FieldValue::Signed)),
        "a new signature field has no value: sign it"
    );
    assert_eq!(one(NewField::text("t", 2, r)), "a widget's page does not exist");
    assert_eq!(
        one(NewField::text("t", 0, rect(10.0, 10.0, 10.0, 30.0))),
        "a widget's rectangle is empty or invalid"
    );
    assert_eq!(
        one(NewField::text("t", 0, rect(0.0, 0.0, f64::NAN, 30.0))),
        "a widget's rectangle is empty or invalid"
    );
    // An invisible signature field is fine.
    add(&pdf, &[NewField::signature("s", 0, rect(0.0, 0.0, 0.0, 0.0))]).unwrap();
    assert_eq!(
        one(NewField::text("t", 0, r).with_widget(NewWidget::new(0, r).with_rotation(45))),
        "a widget's rotation is not a multiple of 90"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_background(Color::Rgb(0.0, 2.0, 0.0))),
        "colour components must be between 0 and 1"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_border(Color::Gray(0.0), -1.0)),
        "invalid border width"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_font_size(f64::INFINITY)),
        "invalid font size"
    );
    assert_eq!(
        one(NewField::text("t", 0, r).with_style(ButtonStyle::Check)),
        "only check boxes and radio buttons have a mark style"
    );
    assert_eq!(
        one(NewField::text("t", 0, rect(0.0, 0.0, 30.0, 8.0))
            .with_font_size(12.0)
            .with_value(FieldValue::Text("does not fit".into()))),
        "the text does not fit in the field"
    );
    assert!(matches!(add(&pdf, &[]), Err(Error::InvalidInput("no fields to add"))));

    // Certified documents, whatever the permissions.
    for p in [
        DocMdpPermissions::FillFormsAndSign,
        DocMdpPermissions::FillFormsSignAndAnnotate,
    ] {
        let doc = Document::parse(&pdf).unwrap();
        let options = SignOptions::default().with_certification(p).with_reserved_size(16);
        let certified = pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap();
        assert!(matches!(
            add(&certified, &[NewField::text("t", 0, r)]),
            Err(Error::NotPermitted(_))
        ));
    }
    // An approval signature does not refuse new fields.
    let signed = {
        let doc = Document::parse(&pdf).unwrap();
        pdfrs::sign::prepare(&doc, &SignOptions::default().with_reserved_size(16))
            .unwrap()
            .embed(&[1])
            .unwrap()
    };
    add(&signed, &[NewField::text("t", 0, r)]).unwrap();

    // FieldMDP: a lock on every field.
    let mut b = text_document(&[""]);
    let sig = b.add(
        "<< /Type /Sig /Reference [<< /Type /SigRef /TransformMethod /FieldMDP \
         /TransformParams << /Type /TransformParams /Action /All /V /1.2 >> >>] >>",
    );
    let lock = b.add(&format!("<< /FT /Sig /T (lock) /V {sig} 0 R /Rect [0 0 0 0] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{lock} 0 R] >> >>"),
    );
    assert!(matches!(
        add(&b.build(), &[NewField::text("t", 0, r)]),
        Err(Error::NotPermitted(_))
    ));

    // XFA.
    let mut b = text_document(&[""]);
    let xfa = b.add_stream("", b"<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\"/>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /XFA {xfa} 0 R >> >>"),
    );
    let xfa = b.build();
    assert!(matches!(
        add(&xfa, &[NewField::text("t", 0, r)]),
        Err(Error::Unsupported(_))
    ));
    let options = AddOptions::default().with_remove_xfa(true);
    let out = form::add_fields(&Document::parse(&xfa).unwrap(), &[NewField::text("t", 0, r)], &options).unwrap();
    let doc = Document::parse(&out).unwrap();
    let acroform = dict(&doc, doc.catalog().unwrap().get("AcroForm").unwrap());
    assert!(acroform.get("XFA").is_none());

    // Repaired documents.
    let mut damaged = pdf.clone();
    damaged.truncate(rfind_bytes(&damaged, b"startxref").unwrap());
    assert!(matches!(
        add(&damaged, &[NewField::text("t", 0, r)]),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn revision_contents() {
    // Indirect /Fields, /DR, /Annots: those objects change, not their holders.
    let mut b = text_document(&[""]);
    let old = b.add("<< /FT /Tx /T (old) /Rect [0 0 9 9] >>");
    let annots = b.add(&format!("[{old} 0 R]"));
    let fields = b.add(&format!("[{old} 0 R]"));
    let fonts = b.add("<< /F1 3 0 R >>");
    let dr = b.add(&format!("<< /Font {fonts} 0 R >>"));
    let acroform = b.add(&format!("<< /Fields {fields} 0 R /DR {dr} 0 R >>"));
    b.set(
        5,
        &format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots {annots} 0 R >>"),
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm {acroform} 0 R >>"),
    );
    let pdf = b.build();
    let appended = form::add_fields_appended(
        &Document::parse(&pdf).unwrap(),
        &[NewField::text("new", 0, rect(100.0, 100.0, 200.0, 120.0))],
        &AddOptions::default(),
    )
    .unwrap();
    let text = String::from_utf8_lossy(&appended);
    let has = |text: &str, n: u32| text.starts_with(&format!("{n} 0 obj")) || text.contains(&format!("\n{n} 0 obj"));
    for (number, changed) in [
        (annots, true),
        (fields, true),
        (fonts, true),
        (dr, false),
        (acroform, false),
        (5, false),
        (1, false),
        (old, false),
    ] {
        assert_eq!(has(&text, number), changed, "object {number}");
    }
    let mut out = pdf.clone();
    out.extend_from_slice(&appended);
    let read = fields_of(&out);
    assert_eq!(read, ["old", "new"]);

    // /Helv already in /DR: nothing about fonts changes.
    let mut b = text_document(&[""]);
    let fonts = b.add("<< /Helv << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >>");
    let acroform = b.add(&format!("<< /Fields [] /DR << /Font {fonts} 0 R >> >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm {acroform} 0 R >>"),
    );
    let pdf = b.build();
    let appended = form::add_fields_appended(
        &Document::parse(&pdf).unwrap(),
        &[NewField::text("new", 0, rect(100.0, 100.0, 200.0, 120.0)).with_value(FieldValue::Text("x".into()))],
        &AddOptions::default(),
    )
    .unwrap();
    let text = String::from_utf8_lossy(&appended);
    assert!(!has(&text, fonts));
    assert!(has(&text, acroform), "/Fields is direct");
}

fn fields_of(pdf: &[u8]) -> Vec<String> {
    fields(pdf).into_iter().map(|f| f.name).collect()
}

#[test]
fn tagged_documents_get_structure_elements() {
    let pdf = tagged_form(true);
    let out = add(
        &pdf,
        &[
            NewField::text("extra", 0, rect(100.0, 400.0, 300.0, 420.0)).with_tooltip("Extra"),
            NewField::radio_buttons("pick")
                .with_button(0, rect(100.0, 350.0, 112.0, 362.0), "a")
                .with_button(0, rect(120.0, 350.0, 132.0, 362.0), "b"),
        ],
    )
    .unwrap();
    let doc = Document::parse(&out).unwrap();
    let root = dict(&doc, doc.catalog().unwrap().get("StructTreeRoot").unwrap());
    assert_eq!(root.get_i64("ParentTreeNextKey"), Some(6));
    let nums: Vec<Object> = common::tree_entries(&doc, root.get("ParentTree").unwrap(), "Nums")
        .into_iter()
        .flat_map(|(k, v)| [k, v])
        .collect();
    let document = dict(&doc, &Object::Reference(pdfrs::ObjId::new(8, 0)));
    let Object::Array(kids) = doc.deref(document.get("K").unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(kids.len(), 6, "3 old elements + 3 new widgets");
    let page = doc.page(0).unwrap();
    assert_eq!(page.dict().get_name("Tabs"), Some(&b"S"[..]));
    for (partial, count) in [("extra", 1), ("pick", 2)] {
        let ws: Vec<Dict> = widgets(&doc, 0)
            .into_iter()
            .filter(|w| {
                let t = w
                    .get("T")
                    .cloned()
                    .or_else(|| dict(&doc, w.get("Parent")?).get("T").cloned());
                t.and_then(|t| t.as_string().map(<[u8]>::to_vec)).as_deref() == Some(partial.as_bytes())
            })
            .collect();
        assert_eq!(ws.len(), count);
        for w in ws {
            let key = w.get_i64("StructParent").expect("widget has /StructParent");
            let at = nums
                .chunks_exact(2)
                .find(|p| p[0].as_i64() == Some(key))
                .map(|p| p[1].clone())
                .expect("parent tree maps the key");
            let element = dict(&doc, &at);
            assert_eq!(element.get_name("S"), Some(&b"Form"[..]));
            assert_eq!(
                element.get("P").and_then(Object::as_reference),
                Some(pdfrs::ObjId::new(8, 0))
            );
            let objr = dict(&doc, element.get("K").unwrap());
            assert_eq!(objr.get_name("Type"), Some(&b"OBJR"[..]));
            assert!(kids.contains(&at));
        }
    }
    // The new fields can then be flattened into the structure.
    let flat = form::flatten(&doc, &["extra"], &FlattenOptions::default()).unwrap();
    assert!(
        Document::parse(&flat)
            .unwrap()
            .form_fields()
            .unwrap()
            .iter()
            .all(|f| f.name != "extra")
    );

    // Untagged documents get no /Tabs and no /StructParent.
    let out = add(&single_page(""), &[NewField::text("t", 0, rect(0.0, 0.0, 50.0, 20.0))]).unwrap();
    let doc = Document::parse(&out).unwrap();
    assert!(doc.page(0).unwrap().dict().get("Tabs").is_none());
    assert!(widgets(&doc, 0)[0].get("StructParent").is_none());
}

#[test]
fn new_keys_go_to_the_last_leaf_of_the_parent_tree() {
    let pdf = tagged_form_with_trees();
    let doc = Document::parse(&pdf).unwrap();
    let extra = NewField::text("extra", 0, rect(100.0, 400.0, 300.0, 420.0)).with_tooltip("Extra");
    let appended = form::add_fields_appended(&doc, &[extra], &AddOptions::default()).unwrap();
    // The last leaf (62) and the root (ParentTreeNextKey); not the other
    // nodes, nor the ID tree.
    for n in [7, 62] {
        assert!(rewrites(&appended, n), "object {n}");
    }
    for n in [60, 61, 63, 64] {
        assert!(!rewrites(&appended, n), "object {n}");
    }
    let out = [pdf, appended].concat();
    let doc = Document::parse(&out).unwrap();
    let leaf = dict(&doc, &Object::Reference(pdfrs::ObjId::new(62, 0)));
    assert_eq!(
        leaf.get("Limits"),
        Some(&Object::Array(vec![Object::Integer(2), Object::Integer(3)]))
    );
    let root = dict(&doc, doc.catalog().unwrap().get("StructTreeRoot").unwrap());
    let keys: Vec<i64> = tree_entries(&doc, root.get("ParentTree").unwrap(), "Nums")
        .into_iter()
        .map(|(k, _)| k.as_i64().unwrap())
        .collect();
    assert_eq!(keys, [0, 1, 2, 3]);
}

#[test]
fn direct_structure_roots_become_objects() {
    for document_element in [true, false] {
        let pdf = tagged_form_direct_root(document_element);
        let extra = NewField::text("extra", 0, rect(100.0, 400.0, 300.0, 420.0)).with_tooltip("Extra");
        let out = add(&pdf, &[extra]).unwrap();
        let doc = Document::parse(&out).unwrap();
        let catalog = doc.catalog().unwrap();
        let Some(&Object::Reference(root_id)) = catalog.get("StructTreeRoot") else {
            panic!("the root is an indirect object")
        };
        // The catalog keeps its other entries, the AcroForm with the field.
        assert_eq!(catalog.get_name("Type"), Some(&b"Catalog"[..]));
        assert!(fields_of(&out).contains(&"extra".to_owned()));
        let root = dict(&doc, &Object::Reference(root_id));
        assert_eq!(root.get_i64("ParentTreeNextKey"), Some(4));
        let widget = widgets(&doc, 0).pop().unwrap();
        assert_eq!(widget.get_i64("StructParent"), Some(3));
        let (_, at) = tree_entries(&doc, root.get("ParentTree").unwrap(), "Nums")
            .into_iter()
            .find(|(k, _)| k.as_i64() == Some(3))
            .expect("the new key is mapped");
        let element = dict(&doc, &at);
        // Its parent: the document element, else the root, now an object.
        let parent = element.get("P").and_then(Object::as_reference).unwrap();
        let expected = if document_element {
            pdfrs::ObjId::new(8, 0)
        } else {
            root_id
        };
        assert_eq!(parent, expected, "document element: {document_element}");
        let Object::Array(kids) = doc
            .deref(dict(&doc, &Object::Reference(parent)).get("K").unwrap())
            .unwrap()
        else {
            panic!("kids")
        };
        assert_eq!(kids.last(), Some(&at));
        assert_eq!(doc.page(0).unwrap().dict().get_name("Tabs"), Some(&b"S"[..]));
    }
}

#[test]
fn fonts_and_pdfa() {
    let pdf = single_page("");
    let r = rect(100.0, 100.0, 300.0, 120.0);
    let omega = || NewField::text("t", 0, r).with_value(FieldValue::Text("AΩ".into()));
    assert_eq!(
        reason(add(&pdf, &[omega()])),
        "the field's font cannot draw this text: set a font (with_font)"
    );
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let options = AddOptions::default().with_font(font.clone());
    let out = form::add_fields(&Document::parse(&pdf).unwrap(), &[omega()], &options).unwrap();
    let doc = Document::parse(&out).unwrap();
    let ap = normal_appearance(&doc, &widgets(&doc, 0)[0]);
    let Object::Stream(s) = ap else { panic!() };
    let resources = dict(&doc, s.dict.get("Resources").unwrap());
    let fonts = dict(&doc, resources.get("Font").unwrap());
    let embedded = dict(&doc, fonts.iter().next().unwrap().1);
    assert_eq!(embedded.get_name("Subtype"), Some(&b"Type0"[..]));

    // PDF/A: text needs an embedded font; empty fields and buttons do not.
    let mut b = text_document(&[""]);
    let metadata = pdfa_metadata(&mut b);
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /Metadata {metadata} 0 R >>"),
    );
    let pdfa = b.build();
    let ascii = || NewField::text("t", 0, r).with_value(FieldValue::Text("AB".into()));
    assert_eq!(
        reason(add(&pdfa, &[ascii()])),
        "PDF/A needs embedded fonts and the field's font is not: set a font (with_font)"
    );
    add(
        &pdfa,
        &[
            NewField::text("t", 0, r),
            NewField::check_box("c", 0, rect(0.0, 0.0, 10.0, 10.0)),
        ],
    )
    .unwrap();
    form::add_fields(&Document::parse(&pdfa).unwrap(), &[ascii()], &options).unwrap();
}

#[test]
fn pdfua_documents() {
    let pdf = pdfua_tagged_form();
    let r = rect(100.0, 400.0, 300.0, 420.0);
    let tooltip = "PDF/UA needs a tooltip on every visible field (with_tooltip)";
    // Every new field needs a tooltip, even without text.
    assert_eq!(reason(add(&pdf, &[NewField::text("t", 0, r)])), tooltip);
    assert_eq!(
        reason(add(&pdf, &[NewField::text("t", 0, r).with_tooltip(" ")])),
        tooltip
    );
    let sig = |r| NewField::signature("s", 0, r);
    assert_eq!(reason(add(&pdf, &[sig(r)])), tooltip);
    add(&pdf, &[sig(r).with_tooltip("Signature")]).unwrap();
    // An invisible signature field needs none.
    add(&pdf, &[sig(rect(0.0, 0.0, 0.0, 0.0))]).unwrap();
    // Text needs an embedded font (ISO 14289-1 7.21.4.1).
    let ab = NewField::text("t", 0, r)
        .with_tooltip("T")
        .with_value(FieldValue::Text("AB".into()));
    assert_eq!(
        reason(add(&pdf, std::slice::from_ref(&ab))),
        "PDF/UA needs embedded fonts and the field's font is not: set a font (with_font)"
    );
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let options = AddOptions::default().with_font(font);
    let new = [
        ab,
        NewField::text("address.street", 0, rect(100.0, 300.0, 300.0, 320.0)).with_tooltip("Street"),
        NewField::check_box("ok", 0, rect(100.0, 350.0, 114.0, 364.0)).with_tooltip("OK"),
    ];
    let out = form::add_fields(&Document::parse(&pdf).unwrap(), &new, &options).unwrap();
    let doc = Document::parse(&out).unwrap();
    let read = doc.form_fields().unwrap();
    assert_eq!(find(&read, "t").value, FieldValue::Text("AB".into()));
    for w in widgets(&doc, 0).iter().skip(3) {
        assert!(w.get("StructParent").is_some());
    }
}

#[test]
fn new_fields_can_be_filled_flattened_and_signed() {
    let pdf = text_document(&["BT /F1 12 Tf 72 740 Td (Form) Tj ET", ""]).build();
    let out = add(&pdf, &every_type()).unwrap();
    let doc = Document::parse(&out).unwrap();
    let filled = form::fill(
        &doc,
        &[
            ("name", FieldValue::Text("Grace".into())),
            ("agree", FieldValue::State("Off".into())),
            ("color", FieldValue::State("Red".into())),
            ("country", FieldValue::Text("FR".into())),
        ],
        &FillOptions::default(),
    )
    .unwrap();
    let read = fields(&filled);
    assert_eq!(find(&read, "name").value, FieldValue::Text("Grace".into()));
    assert_eq!(find(&read, "color").widgets[0].state.as_deref(), Some("Red"));
    assert_eq!(find(&read, "agree").widgets[0].state.as_deref(), Some("Off"));

    let flat = form::flatten_all_except(&Document::parse(&filled).unwrap(), &[], &FlattenOptions::default()).unwrap();
    assert_eq!(fields_of(&flat), ["sig"]);
    assert!(extract(&flat).contains("Grace"));

    // The empty signature field is signed later.
    let options = SignOptions::default()
        .with_create_field(false)
        .with_field_name("sig")
        .with_reserved_size(16);
    let signed = pdfrs::sign::prepare(&Document::parse(&out).unwrap(), &options)
        .unwrap()
        .embed(&[1])
        .unwrap();
    assert_eq!(find(&fields(&signed), "sig").value, FieldValue::Signed);
}

#[test]
fn flags_combine() {
    let flags = FieldFlags::MULTILINE | FieldFlags::READ_ONLY;
    assert!(flags.contains(FieldFlags::MULTILINE) && flags.contains(FieldFlags::READ_ONLY));
    let mut more = flags;
    more |= FieldFlags::REQUIRED;
    assert_eq!(more.bits(), (1 << 12) | 1 | 2);
}

#[test]
fn corpus_documents_get_new_fields() {
    // Every corpus document (private ones included) gets a field of each
    // type on its first and last page. The original bytes are kept, the
    // result parses without repair, the extracted text is unchanged, and the
    // old fields read as before, followed by the new ones. Only counts are
    // printed. With PDFRS_CREATE_OUT=<dir>, writes `<n>.pdf`, `<n>.new.pdf`
    // and `<n>.signed.pdf` (signed visibly) for external checks.
    let out_dir = std::env::var_os("PDFRS_CREATE_OUT").map(std::path::PathBuf::from);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut pdfs = [dir.clone(), dir.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect::<Vec<_>>();
    pdfs.sort();
    let (mut added, mut refused) = (0, 0);
    for (n, path) in pdfs.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        let doc = Document::parse(&data).unwrap();
        let last = doc.page_count().unwrap() - 1;
        let r = |y: f64| rect(20.0, y, 120.0, y + 16.0);
        // Tooltips: PDF/UA wants a /TU on every field.
        let new = [
            NewField::text("pdfrsNew.text", 0, r(20.0)).with_value(FieldValue::Text("Added".into())),
            NewField::check_box("pdfrsNew.check", last, r(40.0)).with_value(FieldValue::State("Yes".into())),
            NewField::radio_buttons("pdfrsNewRadio")
                .with_button(0, rect(130.0, 20.0, 142.0, 32.0), "a")
                .with_button(last, rect(150.0, 20.0, 162.0, 32.0), "b"),
            NewField::combo_box("pdfrsNewCombo", 0, r(60.0), [ChoiceOption::new("x", "X")])
                .with_value(FieldValue::Text("x".into())),
            NewField::signature("pdfrsNewSig", last, rect(0.0, 0.0, 0.0, 0.0)),
        ]
        .map(|f| {
            let tip = format!("New {}", f.name);
            f.with_tooltip(tip)
        });
        let out = match form::add_fields(&doc, &new, &AddOptions::default()) {
            Ok(out) => out,
            Err(Error::NotPermitted(_) | Error::Unsupported(_)) => {
                refused += 1;
                continue;
            }
            Err(e) => panic!("document {n}: {e}"),
        };
        added += 1;
        assert!(out.starts_with(&data), "document {n}");
        if let Some(dir) = &out_dir {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(format!("{n}.pdf")), &data).unwrap();
            std::fs::write(dir.join(format!("{n}.new.pdf")), &out).unwrap();
            // And signed visibly, for the signature widget's structure.
            let options = SignOptions::default()
                .with_rect(rect(20.0, 100.0, 120.0, 130.0))
                .with_tooltip("Signature")
                .with_reserved_size(16);
            let signed = pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap();
            std::fs::write(dir.join(format!("{n}.signed.pdf")), &signed).unwrap();
        }
        let reread = Document::parse(&out).unwrap();
        assert!(!reread.is_repaired(), "document {n}");
        assert_eq!(extract(&out), extract(&data), "document {n}");
        let before = doc.form_fields().unwrap();
        let after = reread.form_fields().unwrap();
        assert_eq!(after.len(), before.len() + new.len(), "document {n}");
        assert!(after[..before.len()] == before[..], "document {n}: old fields changed");
        let names: Vec<&str> = after[before.len()..].iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "pdfrsNew.text",
                "pdfrsNew.check",
                "pdfrsNewRadio",
                "pdfrsNewCombo",
                "pdfrsNewSig"
            ],
            "document {n}"
        );
    }
    eprintln!("corpus: fields added to {added} documents, {refused} refused");
    // CI has no corpus PDFs (the private ones are gitignored).
    assert!(pdfs.is_empty() || added > 0);
}

/// With `PDFRS_CREATE_OUT=<dir>`, writes samples for external checks
/// (pypdf and PyMuPDF read the fields back, MuPDF renders the appearances,
/// veraPDF checks the tagged sample against PDF/UA-1): `910.pdf` (a plain
/// document with every field type), `911.pdf` (a tagged form with new
/// fields), `912.pdf` (a rotated page), `913.pdf` (a PDF/UA form with new
/// fields, with `913.orig.pdf`), `914.pdf` (that form signed visibly),
/// `915.pdf` (signed invisibly) and `916.pdf` (a document timestamp field).
#[test]
fn write_samples() {
    let Some(dir) = std::env::var_os("PDFRS_CREATE_OUT").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = text_document(&["BT /F1 12 Tf 72 740 Td (New fields) Tj ET", ""]).build();
    std::fs::write(dir.join("910.pdf"), add(&pdf, &every_type()).unwrap()).unwrap();
    let tagged = tagged_form(true);
    let new = [
        NewField::text("extra", 0, rect(100.0, 400.0, 300.0, 420.0))
            .with_tooltip("Extra")
            .with_value(FieldValue::Text("Extra".into()))
            .with_border(Color::Gray(0.0), 1.0),
        NewField::check_box("ok", 0, rect(100.0, 350.0, 114.0, 364.0))
            .with_tooltip("OK")
            .with_border(Color::Gray(0.0), 1.0),
    ];
    std::fs::write(dir.join("911.orig.pdf"), &tagged).unwrap();
    std::fs::write(dir.join("911.pdf"), add(&tagged, &new).unwrap()).unwrap();
    let mut b = text_document(&["BT /F1 12 Tf 72 740 Td (Rotated) Tj ET"]);
    b.set(
        5,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 /Resources << /Font << /F1 3 0 R >> >> \
         /Contents 4 0 R >>",
    );
    let rotated = b.build();
    let new = [
        NewField::text("upright", 0, rect(300.0, 100.0, 330.0, 400.0))
            .with_value(FieldValue::Text("Upright".into()))
            .with_border(Color::Rgb(0.0, 0.0, 1.0), 1.0),
        NewField::check_box("tick", 0, rect(350.0, 100.0, 370.0, 120.0))
            .with_value(FieldValue::State("Yes".into()))
            .with_border(Color::Gray(0.0), 1.0),
    ];
    std::fs::write(dir.join("912.pdf"), add(&rotated, &new).unwrap()).unwrap();

    let pdfua = pdfua_tagged_form();
    let font = form::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let new = [
        NewField::text("extra", 0, rect(100.0, 400.0, 300.0, 420.0))
            .with_tooltip("Extra")
            .with_value(FieldValue::Text("AB".into()))
            .with_border(Color::Gray(0.0), 1.0),
        NewField::text("address.street", 0, rect(100.0, 300.0, 300.0, 320.0)).with_tooltip("Street"),
        NewField::check_box("ok", 0, rect(100.0, 350.0, 114.0, 364.0)).with_tooltip("OK"),
        NewField::radio_buttons("pick")
            .with_tooltip("Pick")
            .with_button(0, rect(150.0, 350.0, 162.0, 362.0), "a")
            .with_button(0, rect(170.0, 350.0, 182.0, 362.0), "b"),
        NewField::signature("sig", 0, rect(350.0, 300.0, 500.0, 340.0)).with_tooltip("Signature"),
    ];
    let options = AddOptions::default().with_font(font.clone());
    let out = form::add_fields(&Document::parse(&pdfua).unwrap(), &new, &options).unwrap();
    std::fs::write(dir.join("913.orig.pdf"), &pdfua).unwrap();
    std::fs::write(dir.join("913.pdf"), &out).unwrap();
    let look = pdfrs::sign::Appearance::default().with_font(font).with_text("AB");
    let options = SignOptions::default()
        .with_rect(rect(350.0, 200.0, 500.0, 240.0))
        .with_appearance(look)
        .with_tooltip("Approval")
        .with_reserved_size(16);
    let signed = pdfrs::sign::prepare(&Document::parse(&pdfua).unwrap(), &options)
        .unwrap()
        .embed(&[1])
        .unwrap();
    std::fs::write(dir.join("914.pdf"), signed).unwrap();
    for (n, sub_filter) in [
        (915, pdfrs::sign::SubFilter::AdbePkcs7Detached),
        (916, pdfrs::sign::SubFilter::EtsiRfc3161),
    ] {
        let options = SignOptions::default()
            .with_sub_filter(sub_filter)
            .with_reserved_size(16);
        let signed = pdfrs::sign::prepare(&Document::parse(&pdfua).unwrap(), &options)
            .unwrap()
            .embed(&[1])
            .unwrap();
        std::fs::write(dir.join(format!("{n}.pdf")), signed).unwrap();
    }
}
