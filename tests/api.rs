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
fn writing_and_signing_api() {
    use pdfrs::sign::{Coverage, PreparedSignature, SignOptions, SignatureInfo, SignedData, Signer, SubFilter};
    use pdfrs::write::IncrementalUpdate;

    let pdf = common::single_page("");
    let doc = Document::parse(&pdf).unwrap();
    assert!(!doc.is_repaired());

    let mut update: IncrementalUpdate<'_, '_> = IncrementalUpdate::new(&doc).unwrap();
    let id: ObjId = update.add(Object::Null);
    update.set(id, Object::Integer(1));
    let _ = update.allocate();
    let _: &Document<'_> = update.document();
    let _: pdfrs::Result<Vec<u8>> = update.write_appended();

    let options = SignOptions::default()
        .with_field_name("F")
        .with_page(0)
        .with_rect(Rect::new(0.0, 0.0, 1.0, 1.0))
        .with_sub_filter(SubFilter::AdbePkcs7Detached)
        .with_reserved_size(8)
        .with_signer_name("n")
        .with_reason("r")
        .with_location("l")
        .with_contact_info("c")
        .with_signing_time(std::time::UNIX_EPOCH)
        .with_additional_widget(0, Rect::new(0.0, 0.0, 2.0, 2.0));
    let _: &Vec<pdfrs::sign::Widget> = &options.additional_widgets;
    let existing = SignOptions::default().with_create_field(false);
    let _: bool = existing.create_field;
    let w = pdfrs::sign::Widget::new(0, Rect::new(0.0, 0.0, 1.0, 1.0));
    let _: (usize, Rect) = (w.page, w.rect);
    use pdfrs::sign::{Appearance, ImagePosition, JpegImage};
    let look = Appearance::default()
        .with_text("t")
        .with_font_size(10.0)
        .with_image_position(ImagePosition::Right);
    let _: (&String, Option<f64>, &Option<JpegImage>) = (&look.text, look.font_size, &look.image);
    let _: [ImagePosition; 2] = [look.image_position, ImagePosition::Left];
    let _: fn(Vec<u8>) -> pdfrs::Result<JpegImage> = JpegImage::from_bytes;
    let _: [fn(&JpegImage) -> u32; 2] = [JpegImage::width, JpegImage::height];
    use pdfrs::sign::TrueTypeFont;
    let _: fn(Vec<u8>) -> pdfrs::Result<TrueTypeFont> = TrueTypeFont::from_bytes;
    let _ = |bytes: &[u8]| -> pdfrs::Result<TrueTypeFont> { TrueTypeFont::from_bytes(bytes) };
    let _ = |path: &str| -> pdfrs::Result<TrueTypeFont> { TrueTypeFont::from_file(path) };
    let _ = |path: &std::path::Path| -> pdfrs::Result<TrueTypeFont> { TrueTypeFont::from_file(path) };
    let _: fn(&TrueTypeFont) -> &str = TrueTypeFont::postscript_name;
    let _: fn(&TrueTypeFont, char) -> bool = TrueTypeFont::has_glyph;
    let _: fn(Appearance, TrueTypeFont) -> Appearance = Appearance::with_font;
    let _: &Option<TrueTypeFont> = &look.font;
    let _ = [pdfrs::Error::Io(String::new()), pdfrs::Error::MissingGlyph('x')];
    let prepared: PreparedSignature<'_> = pdfrs::sign::prepare(&doc, &options).unwrap();
    let data: SignedData<'_> = prepared.signed_data();
    let (_parts, _len, _empty, _vec): (&[&[u8]], usize, bool, Vec<u8>) =
        (data.parts(), data.len(), data.is_empty(), data.to_vec());
    let _ = SignedData::from_ranges(b"a", b"b");
    let _: (&[u8], &[u8], Vec<u8>) = (prepared.original(), prepared.appended(), prepared.to_vec());
    let _ = (prepared.byte_range(), prepared.capacity(), prepared.field_name());
    let _: Vec<u8> = prepared.clone().embed_appended(&[1]).unwrap();

    struct Fixed;
    impl Signer for Fixed {
        fn sign(&self, _data: &SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
            Ok(vec![1])
        }
    }
    assert_eq!(Fixed.estimated_size(), None);
    let _: Option<usize> = options.reserved_size;
    assert_eq!(SignOptions::default().reserved_size, None);
    let _: Vec<u8> = pdfrs::sign::sign_appended(&doc, &options, &Fixed).unwrap();
    let signed = pdfrs::sign::sign(&doc, &options, &Fixed).unwrap();
    let doc = Document::parse(&signed).unwrap();
    let sigs: Vec<SignatureInfo> = doc.signatures().unwrap();
    let s = &sigs[0];
    let _: (&String, bool, &Option<String>, &Vec<i64>, &Vec<u8>, Coverage) = (
        &s.field_name,
        s.signed,
        &s.sub_filter,
        &s.byte_range,
        &s.contents,
        s.coverage,
    );
    assert!(s.signed_ranges(&signed).is_some());
    let _: Option<pdfrs::sign::DocMdpPermissions> = s.certification;
    let _: Option<pdfrs::sign::DocMdpPermissions> = doc.docmdp_permissions().unwrap();
    let _ = Error::InvalidInput("x");
    let _ = Error::NotPermitted("x");
    let _ = Error::SeedValue(String::new());
}

#[test]
fn seed_value_api() {
    use pdfrs::sign::{CertSeedValue, LockDocument, SeedValue, SignOptions, SignaturePolicy, Signer, TimestampSeed};

    let options = SignOptions::default().with_lock_document(true);
    let _: Option<bool> = options.lock_document;
    assert_eq!(SignOptions::default().lock_document, None);
    let options = SignOptions::default().with_tooltip("Signature");
    let _: Option<String> = options.tooltip;

    let pdf = common::document_with_empty_signature_fields(
        &[(
            "F",
            [0.0, 0.0, 1.0, 1.0],
            "/SV << /Ff 1 /Cert << /SignaturePolicyOID (1.2.3) >> /TimeStamp << /URL (u) >> >>",
        )],
        false,
    );
    let doc = Document::parse(&pdf).unwrap();
    let seed: SeedValue = doc.seed_value("F").unwrap().unwrap();
    let _: (u32, &Option<String>, &Vec<String>, &Vec<String>, Option<f64>) = (
        seed.flags,
        &seed.filter,
        &seed.sub_filters,
        &seed.digest_methods,
        seed.version,
    );
    let _: (&Vec<String>, Option<i64>, &Vec<String>) = (&seed.reasons, seed.mdp, &seed.legal_attestations);
    let _: (bool, Option<LockDocument>, &Option<String>) =
        (seed.add_rev_info, seed.lock_document, &seed.appearance_filter);
    let _ = [LockDocument::True, LockDocument::False, LockDocument::Auto];
    let flags = [
        SeedValue::FILTER,
        SeedValue::SUB_FILTER,
        SeedValue::V,
        SeedValue::REASONS,
        SeedValue::LEGAL_ATTESTATION,
        SeedValue::ADD_REV_INFO,
        SeedValue::DIGEST_METHOD,
        SeedValue::LOCK_DOCUMENT,
        SeedValue::APPEARANCE_FILTER,
    ];
    assert!(seed.is_required(flags[0]));
    let ts: &TimestampSeed = seed.timestamp.as_ref().unwrap();
    let _: (&Option<String>, bool) = (&ts.url, ts.required);
    let cert: &CertSeedValue = seed.cert.as_ref().unwrap();
    let _: (u32, &Vec<String>) = (cert.flags, &cert.policy_oids);
    let _: [&Vec<Vec<u8>>; 2] = [&cert.subjects, &cert.issuers];
    let _: &Vec<Vec<(String, String)>> = &cert.subject_dns;
    let _: (&Vec<String>, [&Option<String>; 2]) = (&cert.key_usages, [&cert.url, &cert.url_type]);
    let _ = [
        CertSeedValue::SUBJECT,
        CertSeedValue::ISSUER,
        CertSeedValue::OID,
        CertSeedValue::SUBJECT_DN,
        CertSeedValue::KEY_USAGE,
        CertSeedValue::URL,
    ];
    assert!(!cert.is_required(CertSeedValue::SUBJECT));
    let policy: &SignaturePolicy = cert.signature_policy.as_ref().unwrap();
    let _: (&String, &Option<Vec<u8>>, &Option<String>, &Vec<String>) = (
        &policy.oid,
        &policy.hash_value,
        &policy.hash_algorithm,
        &policy.commitment_types,
    );

    struct Fixed;
    impl Signer for Fixed {
        fn sign(&self, _data: &pdfrs::sign::SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
            Ok(vec![1])
        }
    }
    let _: pdfrs::Result<()> = Fixed.check_seed_value(&seed);
}

#[cfg(feature = "form")]
#[test]
fn form_reading_api() {
    use pdfrs::form::{ChoiceOption, FieldFlags, FieldType, FieldValue, FieldWidget, FormField};
    assert_send_sync::<FormField>();
    let _ = |doc: &Document<'_>| -> pdfrs::Result<Vec<FormField>> { doc.form_fields() };
    let read = |f: &FormField| {
        let _: (&String, &Option<String>, FieldType, FieldFlags) = (&f.name, &f.alternate_name, f.field_type, f.flags);
        let _: (&FieldValue, &FieldValue, &Vec<ChoiceOption>, Option<u32>) =
            (&f.value, &f.default_value, &f.options, f.max_len);
        let _: &Vec<FieldWidget> = &f.widgets;
    };
    let _ = read;
    fn widget(w: &FieldWidget) -> (Option<usize>, Option<Rect>, Option<&str>, Option<&str>) {
        (w.page, w.rect, w.on_state.as_deref(), w.state.as_deref())
    }
    fn option(o: &ChoiceOption) -> (&str, &str) {
        (&o.export, &o.display)
    }
    let _ = (widget, option);
    let _ = [
        FieldType::Text,
        FieldType::CheckBox,
        FieldType::RadioButton,
        FieldType::PushButton,
        FieldType::ComboBox,
        FieldType::ListBox,
        FieldType::Signature,
    ];
    let value = |v: FieldValue| match v {
        FieldValue::None | FieldValue::Signed => 0,
        FieldValue::Text(s) | FieldValue::State(s) => s.len(),
        FieldValue::Choices(c) => c.len(),
        _ => 0,
    };
    let _ = value;
    let flags = [
        FieldFlags::READ_ONLY,
        FieldFlags::REQUIRED,
        FieldFlags::NO_EXPORT,
        FieldFlags::MULTILINE,
        FieldFlags::PASSWORD,
        FieldFlags::NO_TOGGLE_TO_OFF,
        FieldFlags::RADIO,
        FieldFlags::PUSHBUTTON,
        FieldFlags::COMBO,
        FieldFlags::EDIT,
        FieldFlags::SORT,
        FieldFlags::FILE_SELECT,
        FieldFlags::MULTI_SELECT,
        FieldFlags::DO_NOT_SPELL_CHECK,
        FieldFlags::DO_NOT_SCROLL,
        FieldFlags::COMB,
        FieldFlags::RICH_TEXT,
        FieldFlags::RADIOS_IN_UNISON,
        FieldFlags::COMMIT_ON_SEL_CHANGE,
    ];
    let _: u32 = flags[0].bits();
    assert!(FieldFlags::default().contains(FieldFlags::default()));
}

#[cfg(feature = "form")]
#[test]
fn form_filling_api() {
    use pdfrs::form::{self, AppearanceMode, FieldValue, FillOptions};
    let options = FillOptions::default().with_appearances(AppearanceMode::NeedAppearances);
    let _: AppearanceMode = options.appearances;
    let _: Option<form::TrueTypeFont> = options.font.clone();
    let _: bool = options.fill_read_only;
    let _ = FillOptions::default().with_fill_read_only(true);
    let _: bool = options.remove_xfa;
    let _ = FillOptions::default().with_remove_xfa(true);
    let _ = |doc: &Document<'_>, names: Option<&[&str]>, o: &FillOptions| -> pdfrs::Result<Vec<u8>> {
        form::reset(doc, names, o)
    };
    let _ = |doc: &Document<'_>, names: Option<&[&str]>, o: &FillOptions| -> pdfrs::Result<Vec<u8>> {
        form::reset_appended(doc, names, o)
    };
    let _ = |bytes: Vec<u8>| -> pdfrs::Result<FillOptions> {
        Ok(FillOptions::default().with_font(form::TrueTypeFont::from_bytes(bytes)?))
    };
    let _ = [AppearanceMode::Generate, AppearanceMode::NeedAppearances];
    let _ = |doc: &Document<'_>, values: &[(&str, FieldValue)]| -> pdfrs::Result<Vec<u8>> {
        form::fill(doc, values, &options)
    };
    let _ = |doc: &Document<'_>, values: &[(&str, FieldValue)], o: &FillOptions| -> pdfrs::Result<Vec<u8>> {
        form::fill_appended(doc, values, o)
    };
    let e = Error::FormField {
        field: "a.b".into(),
        reason: "no field with this name",
    };
    assert_eq!(e.to_string(), "form field \"a.b\": no field with this name");
}

#[cfg(feature = "form")]
#[test]
fn form_creation_api() {
    use pdfrs::Rect;
    use pdfrs::form::{
        self, AddOptions, Alignment, ButtonStyle, ChoiceOption, Color, FieldFlags, FieldType, FieldValue, NewField,
        NewWidget,
    };
    type Op = fn(&Document<'_>, &[NewField], &AddOptions) -> pdfrs::Result<Vec<u8>>;
    let _: [Op; 2] = [form::add_fields, form::add_fields_appended];
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    let widget = NewWidget::new(0, r).with_on_state("On").with_rotation(90);
    let _: (usize, Rect, Option<String>, Option<i32>) =
        (widget.page, widget.rect, widget.on_state.clone(), widget.rotation);
    let field = NewField::text("t", 0, r)
        .with_widget(widget)
        .with_button(0, r, "x")
        .with_value(FieldValue::None)
        .with_default_value(FieldValue::None)
        .with_flags(FieldFlags::MULTILINE | FieldFlags::READ_ONLY)
        .with_max_len(3)
        .with_tooltip("tip")
        .with_font_size(0.0)
        .with_text_color(Color::Gray(0.0))
        .with_alignment(Alignment::Center)
        .with_border(Color::Rgb(0.0, 0.0, 0.0), 1.0)
        .with_background(Color::Cmyk(0.0, 0.0, 0.0, 0.0))
        .with_style(ButtonStyle::Check);
    let _: (
        &String,
        FieldType,
        &Vec<NewWidget>,
        &FieldValue,
        &FieldValue,
        FieldFlags,
    ) = (
        &field.name,
        field.field_type,
        &field.widgets,
        &field.value,
        &field.default_value,
        field.flags,
    );
    let _: (&Vec<ChoiceOption>, Option<u32>, &Option<String>, f64, Color, Alignment) = (
        &field.options,
        field.max_len,
        &field.tooltip,
        field.font_size,
        field.text_color,
        field.alignment,
    );
    let _: (Option<(Color, f64)>, Option<Color>, Option<ButtonStyle>) = (field.border, field.background, field.style);
    let options = [ChoiceOption::new("e", "d")];
    let _ = [
        NewField::check_box("c", 0, r),
        NewField::radio_buttons("r"),
        NewField::combo_box("c", 0, r, options.clone()),
        NewField::list_box("l", 0, r, options),
        NewField::signature("s", 0, r),
    ];
    let _ = [
        ButtonStyle::Circle,
        ButtonStyle::Cross,
        ButtonStyle::Square,
        ButtonStyle::Diamond,
    ];
    let _ = [Alignment::Left, Alignment::Right];
    let mut flags = FieldFlags::default();
    flags |= FieldFlags::REQUIRED;
    let add = AddOptions::default().with_remove_xfa(true);
    let _: (bool, Option<form::TrueTypeFont>) = (add.remove_xfa, add.font.clone());
    let _ = |bytes: Vec<u8>| -> pdfrs::Result<AddOptions> {
        Ok(AddOptions::default().with_font(form::TrueTypeFont::from_bytes(bytes)?))
    };
}

#[cfg(feature = "append")]
#[test]
fn append_api() {
    use pdfrs::append::{self, Annotations, AppendOptions, Source};
    type Op = fn(&Document<'_>, &[Source<'_, '_>], &AppendOptions) -> pdfrs::Result<Vec<u8>>;
    let _: [Op; 2] = [append::append, append::append_appended];
    let _ = |doc: &Document<'_>, image: &[u8]| {
        let _: [Source<'_, '_>; 5] = [
            Source::blank(595.0, 842.0),
            Source::document(doc),
            Source::pages(doc, [0, 2]),
            Source::image(image),
            Source::image(image).with_alt_text("alt"),
        ];
    };
    let options = AppendOptions::default()
        .with_annotations(Annotations::Flatten)
        .with_max_image_dpi(Some(150))
        .with_jpeg_quality(90);
    let _: (Annotations, Option<u32>, u8) = (options.annotations, options.max_image_dpi, options.jpeg_quality);
    assert_eq!(
        (
            AppendOptions::default().max_image_dpi,
            AppendOptions::default().jpeg_quality
        ),
        (Some(72), 85)
    );
    let _ = [Annotations::Keep, Annotations::Remove, Annotations::default()];
}

#[cfg(feature = "form")]
#[test]
fn form_flattening_api() {
    use pdfrs::form::{self, FlattenOptions};
    type Op = fn(&Document<'_>, &[&str], &FlattenOptions) -> pdfrs::Result<Vec<u8>>;
    let _: [Op; 6] = [
        form::flatten,
        form::flatten_appended,
        form::flatten_all_except,
        form::flatten_all_except_appended,
        form::remove,
        form::remove_appended,
    ];
    let options = FlattenOptions::default().with_remove_xfa(true);
    let _: bool = options.remove_xfa;
    let _: Option<form::TrueTypeFont> = options.font.clone();
    let _ = |bytes: Vec<u8>| -> pdfrs::Result<FlattenOptions> {
        Ok(FlattenOptions::default().with_font(form::TrueTypeFont::from_bytes(bytes)?))
    };
}

#[cfg(feature = "pades")]
#[test]
fn trust_validation_api() {
    use pdfrs::sign::SignatureInfo;
    use pdfrs::sign::pades::{
        self, Certificate, ChainCertificate, RevocationChecking, RevocationFetcher, RevocationKind, RevocationOrigin,
        RevocationReason, RevocationStatus, TrustIssue, TrustReport, TrustStatus, ValidationContext, ValidationData,
        VerificationReport,
    };
    use std::time::SystemTime;

    struct Offline;
    impl RevocationFetcher for Offline {
        fn fetch_ocsp(&self, _url: &str, _request: &[u8]) -> pdfrs::Result<Vec<u8>> {
            Err(Error::Io("offline".into()))
        }
        fn fetch_crl(&self, _url: &str) -> pdfrs::Result<Vec<u8>> {
            Err(Error::Io("offline".into()))
        }
    }

    #[allow(dead_code)]
    fn compiles(doc: &Document<'_>, root: Certificate) -> pdfrs::Result<()> {
        let context = ValidationContext::new()
            .with_trust_root(root.clone())
            .with_trust_roots(vec![root.clone()])
            .with_intermediate(root)
            .with_validation_data(ValidationData::default())
            .with_fetcher(Offline)
            .with_time(SystemTime::now())
            .with_revocation_checking(RevocationChecking::IfAvailable);
        let _: Vec<(SignatureInfo, VerificationReport)> = doc.validate_signatures(&context)?;
        for (_, report) in pades::validate(doc, &context)? {
            let _: bool = report.is_trusted();
            let _: Option<TrustReport> = report.timestamp.and_then(|t| t.trust);
            let Some(trust) = report.trust else { continue };
            let _: (TrustStatus, SystemTime, bool) = (trust.status, trust.validation_time, trust.time_from_timestamp);
            for issue in &trust.issues {
                let _: String = issue.to_string();
                if let TrustIssue::Revoked { certificate, time } = issue {
                    let _: (&String, &SystemTime) = (certificate, time);
                }
            }
            for ChainCertificate {
                certificate,
                revocation,
                ..
            } in trust.chain
            {
                let _: Certificate = certificate;
                match revocation {
                    RevocationStatus::Good { source } => {
                        let _: (RevocationKind, RevocationOrigin) = (source.kind, source.origin);
                    }
                    RevocationStatus::Revoked { time, reason, source } => {
                        let _: (SystemTime, Option<RevocationReason>, RevocationKind) = (time, reason, source.kind);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    assert_send_sync::<ValidationContext>();
    assert_send_sync::<TrustReport>();
    assert_eq!(RevocationChecking::default(), RevocationChecking::Required);
    assert!(
        TrustIssue::NoChain {
            certificate: "CN=Alice".into()
        }
        .to_string()
        .contains("no path to a trust root")
    );
}

#[test]
fn errors_display_meaningfully() {
    let e = Error::PageOutOfRange { index: 3, count: 1 };
    assert_eq!(e.to_string(), "page index 3 out of range (document has 1 pages)");
}
