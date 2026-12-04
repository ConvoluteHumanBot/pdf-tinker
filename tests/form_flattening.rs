//! Flattening and removing form fields (`form::flatten`,
//! `form::flatten_all_except`, `form::remove`).

mod common;

use common::*;
use pdfrs::form::{self, FieldValue, FillOptions, FlattenOptions};
use pdfrs::sign::{DocMdpPermissions, SignOptions};
use pdfrs::{Document, Error, Object};

fn opts() -> FlattenOptions {
    FlattenOptions::default()
}

fn flatten(pdf: &[u8], names: &[&str]) -> pdfrs::Result<Vec<u8>> {
    form::flatten(&Document::parse(pdf).unwrap(), names, &opts())
}

fn names(pdf: &[u8]) -> Vec<String> {
    let fields = Document::parse(pdf).unwrap().form_fields().unwrap();
    fields.into_iter().map(|f| f.name).collect()
}

/// The decoded content of page `index`.
fn content(pdf: &[u8], index: usize) -> String {
    let doc = Document::parse(pdf).unwrap();
    let page = doc.page(index).unwrap();
    String::from_utf8_lossy(&doc.page_content(&page).unwrap()).into_owned()
}

/// The text of page `index`.
fn page_text(pdf: &[u8], index: usize) -> String {
    let doc = Document::parse(pdf).unwrap();
    pdfrs::text::TextExtractor::new(&doc).page_text(index).unwrap()
}

/// The number of entries in page `index`'s `/Annots`.
fn annots(pdf: &[u8], index: usize) -> usize {
    let doc = Document::parse(pdf).unwrap();
    let page = doc.page(index).unwrap();
    match page.dict().get("Annots").map(|a| doc.deref(a)) {
        Some(Ok(Object::Array(items))) => items.len(),
        _ => 0,
    }
}

fn reason(result: pdfrs::Result<Vec<u8>>) -> &'static str {
    match result {
        Err(Error::FormField { reason, .. }) => reason,
        other => panic!("expected a FormField error, got {:?}", other.map(|v| v.len())),
    }
}

/// One page ("Body") whose widgets are `widgets` (merged field and widget
/// dictionaries, listed in the AcroForm and the page's `/Annots`); `extra`
/// objects are added first (numbered from 6), for appearance streams.
fn widget_document(extra: &[(&str, &[u8])], widgets: &[&str]) -> Vec<u8> {
    let mut b = text_document(&["BT /F1 12 Tf 72 740 Td (Body) Tj ET"]);
    for (dict, data) in extra {
        b.add_stream(dict, data);
    }
    let refs: Vec<String> = widgets.iter().map(|w| format!("{} 0 R", b.add(w))).collect();
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
             /Contents 4 0 R /Annots [{}] >>",
            refs.join(" ")
        ),
    );
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{}] /DA (/Helv 0 Tf 0 g) >> >>",
            refs.join(" ")
        ),
    );
    b.build()
}

#[test]
fn flattening_draws_the_appearance_into_the_page() {
    let pdf = sample_form_with(false, false);
    // `Name` has a value but no appearance: one is generated first.
    assert!(!page_text(&pdf, 0).contains("Ada Lovelace"));
    let out = flatten(&pdf, &["Name"]).unwrap();
    assert!(out.starts_with(&pdf), "the original bytes are kept");
    assert!(!Document::parse(&out).unwrap().is_repaired());
    // The field is gone, the others are left.
    let left = names(&out);
    assert!(!left.contains(&"Name".to_owned()));
    assert_eq!(left.len(), names(&pdf).len() - 1);
    assert_eq!(annots(&out, 0), annots(&pdf, 0) - 1);
    // Its text is page content now: text extraction reads it.
    assert!(page_text(&out, 0).contains("Ada Lovelace"));
    assert!(page_text(&out, 0).contains("Application form"));
    // The original content is wrapped in q ... Q; the appearance follows.
    let page = content(&out, 0);
    assert!(page.starts_with("q\n"), "{page}");
    assert!(page.contains("Q\nq 1 0 0 1 100 700 cm /PdfrsFm1 Do Q\n"), "{page}");

    // A filled field: its new appearance is drawn.
    let doc = Document::parse(&pdf).unwrap();
    let filled = form::fill(
        &doc,
        &[("Name", FieldValue::Text("Grace Hopper".into()))],
        &FillOptions::default(),
    )
    .unwrap();
    let out = flatten(&filled, &["Name"]).unwrap();
    assert!(page_text(&out, 0).contains("Grace Hopper"));
}

#[test]
fn a_name_covers_the_fields_below_it() {
    let pdf = sample_form_with(false, false);
    let out = flatten(&pdf, &["address"]).unwrap();
    let left = names(&out);
    assert!(!left.iter().any(|n| n.starts_with("address")), "{left:?}");
    // The parent left without children goes from /Fields too.
    let doc = Document::parse(&out).unwrap();
    let acroform = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    let Some(Object::Array(fields)) = acroform.get("Fields") else {
        panic!("no /Fields")
    };
    assert_eq!(fields.len(), 8);
    assert!(page_text(&out, 0).contains("Torino"));
    assert_eq!(annots(&out, 0), annots(&pdf, 0) - 2);
    // One child only: the parent stays, with the other child.
    let out = flatten(&pdf, &["address.city"]).unwrap();
    assert!(names(&out).contains(&"address.street".to_owned()));
    assert!(!names(&out).contains(&"address.city".to_owned()));
}

#[test]
fn flattening_everything_but_some_fields() {
    let pdf = sample_form_with(true, false);
    let doc = Document::parse(&pdf).unwrap();
    // Signature fields are always kept.
    let out = form::flatten_all_except(&doc, &["Name"], &opts()).unwrap();
    assert_eq!(names(&out), ["Name", "sig"]);
    let out = form::flatten_all_except(&doc, &[], &opts()).unwrap();
    assert_eq!(names(&out), ["sig"]);
    assert_eq!(annots(&out, 1), 0);
    // The page-2 text field shows its stream value.
    assert!(page_text(&out, 1).contains("Line 1 Line 2"), "{}", page_text(&out, 1));
    // Unknown names to keep are an error.
    assert_eq!(
        reason(form::flatten_all_except(&doc, &["nope"], &opts())),
        "no field with this name"
    );
    // The revision alone appends to the original.
    let appended = form::flatten_all_except_appended(&doc, &[], &opts()).unwrap();
    assert_eq!([&pdf[..], &appended[..]].concat(), out);
}

#[test]
fn nothing_to_flatten() {
    let pdf = sample_form(false);
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(form::flatten(&doc, &[], &opts()).unwrap(), pdf);
    assert!(form::flatten_appended(&doc, &[], &opts()).unwrap().is_empty());
    assert!(form::remove_appended(&doc, &[], &opts()).unwrap().is_empty());
    // Only signature fields: nothing for flatten_all_except.
    let only_sig = document_with_empty_signature_fields(&[("Sig1", [10.0, 10.0, 110.0, 60.0], "")], false);
    let doc = Document::parse(&only_sig).unwrap();
    assert_eq!(form::flatten_all_except(&doc, &[], &opts()).unwrap(), only_sig);
}

#[test]
fn button_states_hidden_widgets_and_optional_content() {
    // 6: an appearance (10 x 10 box) for every widget; 7: an optional
    // content group.
    let ap = (
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
        &b"0 g 0 0 10 10 re f"[..],
    );
    let ocg = ("/Type /OCG /Name (Layer)", &b""[..]);
    let pdf = widget_document(
        &[ap, ocg],
        &[
            "<< /Type /Annot /Subtype /Widget /FT /Btn /T (on) /V /Yes /AS /Yes /Rect [100 700 112 712] \
             /AP << /N << /Yes 6 0 R /Off 6 0 R >> >> >>",
            "<< /Type /Annot /Subtype /Widget /FT /Btn /T (hidden) /F 2 /V /Yes /AS /Yes /Rect [100 600 112 612] \
             /AP << /N << /Yes 6 0 R /Off 6 0 R >> >> >>",
            "<< /Type /Annot /Subtype /Widget /FT /Btn /T (layer) /OC 7 0 R /V /Yes /AS /Yes /Rect [100 500 110 510] \
             /AP << /N << /Yes 6 0 R >> >> >>",
            // No state selected among several: nothing to draw.
            "<< /Type /Annot /Subtype /Widget /FT /Btn /T (nostate) /Rect [100 400 110 410] \
             /AP << /N << /Yes 6 0 R /Off 6 0 R >> >> >>",
        ],
    );
    let doc = Document::parse(&pdf).unwrap();
    let out = form::flatten_all_except(&doc, &[], &opts()).unwrap();
    assert!(names(&out).is_empty());
    assert_eq!(annots(&out, 0), 0);
    let page = content(&out, 0);
    // The 10 x 10 box fitted to the 12 x 12 rectangle.
    assert!(page.contains("q 1.2 0 0 1.2 100 700 cm /PdfrsFm1 Do Q\n"), "{page}");
    // The hidden widget and the one without a state are not drawn.
    assert!(!page.contains(" 600 cm") && !page.contains(" 400 cm"), "{page}");
    // Optional content: drawn inside the widget's group.
    assert!(
        page.contains("/OC /PdfrsOC1 BDC\nq 1 0 0 1 100 500 cm /PdfrsFm2 Do Q\nEMC\n"),
        "{page}"
    );
    let reread = Document::parse(&out).unwrap();
    let resources = reread.page(0).unwrap().resources().unwrap().clone();
    let properties = reread.resolve_dict(resources.get("Properties").unwrap()).unwrap();
    assert_eq!(
        properties.get("PdfrsOC1"),
        Some(&Object::Reference(pdfrs::ObjId::new(7, 0)))
    );
    // The page keeps its own resources.
    assert!(resources.get("Font").is_some());
}

#[test]
fn appearance_placement() {
    // A box rotated by its /Matrix (90°): 20 x 10 becomes 10 x 20, which
    // is the rectangle's size; no scaling.
    let rotated = (
        "/Type /XObject /Subtype /Form /BBox [0 0 20 10] /Matrix [0 1 -1 0 10 0]",
        &b""[..],
    );
    // Without /Subtype: copied as a form XObject.
    let bare = ("/BBox [5 5 15 25]", &b""[..]);
    let pdf = widget_document(
        &[rotated, bare],
        &[
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (r) /Rect [100 100 110 120] /AP << /N 6 0 R >> >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (b) /Rect [200 200 220 240] /AP << /N 7 0 R >> >>",
        ],
    );
    let out = flatten(&pdf, &["r", "b"]).unwrap();
    let page = content(&out, 0);
    assert!(page.contains("q 1 0 0 1 100 100 cm /PdfrsFm1 Do Q\n"), "{page}");
    // 10 x 20 box at (5, 5) to a 20 x 40 rectangle at (200, 200).
    assert!(page.contains("q 2 0 0 2 190 190 cm /PdfrsFm2 Do Q\n"), "{page}");
    let doc = Document::parse(&out).unwrap();
    let resources = doc.page(0).unwrap().resources().unwrap().clone();
    let xobjects = doc.resolve_dict(resources.get("XObject").unwrap()).unwrap();
    assert_eq!(
        xobjects.get("PdfrsFm1"),
        Some(&Object::Reference(pdfrs::ObjId::new(6, 0)))
    );
    let copy = doc.deref(xobjects.get("PdfrsFm2").unwrap()).unwrap();
    assert_eq!(copy.as_stream().unwrap().dict.get_name("Subtype"), Some(&b"Form"[..]));
}

#[test]
fn inherited_resources_and_contents_arrays() {
    // Resources on the page tree node, contents as an array.
    let mut b = text_document(&["BT /F1 12 Tf 72 740 Td (One) Tj ET"]);
    let second = b.add_stream("", b"BT /F1 12 Tf 72 700 Td (Two) Tj ET");
    let ap = b.add_stream("/Subtype /Form /BBox [0 0 10 10]", b"0 0 10 10 re f");
    let w = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (w) /Rect [0 0 10 10] /AP << /N {ap} 0 R >> >>"
    ));
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents [4 0 R {second} 0 R] /Annots [{w} 0 R] >>"
        ),
    );
    b.set(
        2,
        "<< /Type /Pages /Kids [5 0 R] /Count 1 /Resources << /Font << /F1 3 0 R >> >> >>",
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{w} 0 R] >> >>"),
    );
    let pdf = b.build();
    let out = flatten(&pdf, &["w"]).unwrap();
    let text = page_text(&out, 0);
    assert!(text.contains("One") && text.contains("Two"), "{text}");
    let doc = Document::parse(&out).unwrap();
    let page = doc.page(0).unwrap();
    let resources = doc.resolve_dict(page.dict().get("Resources").unwrap()).unwrap();
    assert!(resources.get("Font").is_some() && resources.get("XObject").is_some());
    let Some(Object::Array(parts)) = page.dict().get("Contents") else {
        panic!("no contents array")
    };
    assert_eq!(parts.len(), 4, "q, the two original streams, the appearances");
}

#[test]
fn removing_fields() {
    let pdf = sample_form_with(false, false);
    let doc = Document::parse(&pdf).unwrap();
    let out = form::remove(&doc, &["Name", "agree"], &opts()).unwrap();
    assert!(out.starts_with(&pdf));
    let left = names(&out);
    assert!(!left.contains(&"Name".to_owned()) && !left.contains(&"agree".to_owned()));
    assert_eq!(left.len(), names(&pdf).len() - 2);
    assert_eq!(annots(&out, 0), annots(&pdf, 0) - 1);
    assert_eq!(annots(&out, 1), annots(&pdf, 1) - 1);
    // Nothing is drawn: the page content and the text are unchanged.
    assert_eq!(content(&out, 0), content(&pdf, 0));
    assert_eq!(extract(&out), extract(&pdf));
    // An unsigned signature field can be removed.
    let out = form::remove(&doc, &["sig"], &opts()).unwrap();
    assert!(!names(&out).contains(&"sig".to_owned()));
    let appended = form::remove_appended(&doc, &["sig"], &opts()).unwrap();
    assert_eq!([&pdf[..], &appended[..]].concat(), out);
}

#[test]
fn refusals() {
    let pdf = sample_form_with(false, false);
    assert_eq!(reason(flatten(&pdf, &["nope"])), "no field with this name");
    assert_eq!(reason(flatten(&pdf, &["Nam"])), "no field with this name");

    // A signed signature field.
    let signed = {
        let doc = Document::parse(&pdf).unwrap();
        let options = SignOptions::default()
            .with_create_field(false)
            .with_field_name("sig")
            .with_reserved_size(16);
        pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap()
    };
    assert_eq!(
        reason(flatten(&signed, &["sig"])),
        "a signed signature field cannot be flattened or removed"
    );
    assert_eq!(
        reason(form::remove(&Document::parse(&signed).unwrap(), &["sig"], &opts())),
        "a signed signature field cannot be flattened or removed"
    );
    // Approval signatures allow it; the signed field is kept.
    let out = form::flatten_all_except(&Document::parse(&signed).unwrap(), &[], &opts()).unwrap();
    assert_eq!(names(&out), ["sig"]);

    // Certified documents, whatever the permissions.
    for p in [
        DocMdpPermissions::FillFormsAndSign,
        DocMdpPermissions::FillFormsSignAndAnnotate,
    ] {
        let doc = Document::parse(&pdf).unwrap();
        let options = SignOptions::default().with_certification(p).with_reserved_size(16);
        let certified = pdfrs::sign::prepare(&doc, &options).unwrap().embed(&[1]).unwrap();
        assert!(matches!(flatten(&certified, &["Name"]), Err(Error::NotPermitted(_))));
        let doc = Document::parse(&certified).unwrap();
        assert!(matches!(
            form::remove(&doc, &["Name"], &opts()),
            Err(Error::NotPermitted(_))
        ));
    }

    // Fields locked by a signature (FieldMDP).
    let mut b = text_document(&[""]);
    let name = b.add("<< /FT /Tx /T (Name) /Rect [0 0 9 9] >>");
    let free = b.add("<< /FT /Tx /T (free) /Rect [0 0 9 9] >>");
    let sig = b.add(
        "<< /Type /Sig /Reference [<< /Type /SigRef /TransformMethod /FieldMDP \
         /TransformParams << /Type /TransformParams /Action /Include /Fields [(Name)] /V /1.2 >> >>] >>",
    );
    let lock = b.add(&format!("<< /FT /Sig /T (lock) /V {sig} 0 R /Rect [0 0 0 0] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{name} 0 R {free} 0 R {lock} 0 R] >> >>"),
    );
    let locked = b.build();
    assert!(matches!(flatten(&locked, &["Name"]), Err(Error::NotPermitted(_))));
    // Kept by flatten_all_except.
    let out = form::flatten_all_except(&Document::parse(&locked).unwrap(), &[], &opts()).unwrap();
    assert_eq!(names(&out), ["Name", "lock"]);

    // Repaired documents.
    let mut damaged = pdf.clone();
    let at = rfind_bytes(&damaged, b"startxref").unwrap();
    damaged.truncate(at);
    let doc = Document::parse(&damaged).unwrap();
    assert!(doc.is_repaired());
    assert!(matches!(
        form::flatten(&doc, &["Name"], &opts()),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn xfa_forms() {
    let mut b = text_document(&[""]);
    let xfa = b.add_stream("", b"<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\"/>");
    let name = b.add("<< /FT /Tx /T (Name) /V (x) /Rect [100 700 300 720] /DA (/Helv 0 Tf 0 g) >>");
    let acroform = b.add(&format!("<< /Fields [{name} 0 R] /XFA [(xdp:xdp) {xfa} 0 R] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm {acroform} 0 R >>"),
    );
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    assert!(matches!(
        form::flatten(&doc, &["Name"], &opts()),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        form::remove(&doc, &["Name"], &opts()),
        Err(Error::Unsupported(_))
    ));
    let out = form::remove(&doc, &["Name"], &opts().with_remove_xfa(true)).unwrap();
    let reread = Document::parse(&out).unwrap();
    let form = reread
        .resolve_dict(reread.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert!(form.get("XFA").is_none());
    assert_eq!(form.get("Fields"), Some(&Object::Array(Vec::new())));
}

#[test]
fn need_appearances_regenerates() {
    // The stored appearance is stale ("old"); /NeedAppearances asks for new
    // ones, so the value is drawn instead.
    let mut b = text_document(&[""]);
    let ap = b.add_stream(
        "/Subtype /Form /BBox [0 0 200 20] /Resources << /Font << /F1 3 0 R >> >>",
        b"BT /F1 10 Tf 2 5 Td (old) Tj ET",
    );
    let w = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (t) /V (new) /DA (/Helv 10 Tf 0 g) /Rect [100 700 300 720] \
         /AP << /N {ap} 0 R >> >>"
    ));
    b.set(
        5,
        &format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [{w} 0 R] >>"),
    );
    let catalog = |need: bool| {
        format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{w} 0 R] /NeedAppearances {need} >> >>")
    };
    b.set(1, &catalog(false));
    let stored = b.build();
    b.set(1, &catalog(true));
    let stale = b.build();
    assert_eq!(page_text(&flatten(&stored, &["t"]).unwrap(), 0).trim(), "old");
    assert_eq!(page_text(&flatten(&stale, &["t"]).unwrap(), 0).trim(), "new");
}

fn object<'a>(doc: &Document<'a>, n: u32) -> pdfrs::Dict<'a> {
    doc.resolve_dict(&Object::Reference(pdfrs::ObjId::new(n, 0))).unwrap()
}

fn reference(n: u32) -> Object<'static> {
    Object::Reference(pdfrs::ObjId::new(n, 0))
}

/// The parent tree's entries, in key order (and its `/Limits` checked).
fn parent_tree<'a>(doc: &Document<'a>) -> Vec<(i64, Object<'a>)> {
    let root = object(doc, 7);
    let entries = common::tree_entries(doc, root.get("ParentTree").unwrap(), "Nums");
    let entries: Vec<(i64, Object<'a>)> = entries.into_iter().map(|(k, v)| (k.as_i64().unwrap(), v)).collect();
    assert!(entries.windows(2).all(|w| w[0].0 < w[1].0), "keys in order");
    entries
}

/// The `/PrintField` attributes of an element: role and checked state.
fn print_field<'a>(doc: &Document<'a>, element: &pdfrs::Dict<'a>) -> (Vec<u8>, Option<Vec<u8>>) {
    let a = doc.resolve_dict(element.get("A").unwrap()).unwrap();
    assert_eq!(a.get_name("O"), Some(&b"PrintField"[..]));
    (
        a.get_name("Role").unwrap().to_vec(),
        a.get_name("Checked").map(<[u8]>::to_vec),
    )
}

#[test]
fn flattening_keeps_the_structure_of_tagged_documents() {
    let pdf = tagged_form(true);
    let out = flatten(&pdf, &["name", "check", "plain"]).unwrap();
    // The drawings are marked content of their /Form elements (MCIDs after
    // the page's 0); the untagged widget is an artifact.
    let page = content(&out, 0);
    assert!(
        page.contains("/Form <</MCID 1>> BDC\nq 1 0 0 1 100 700 cm /PdfrsFm1 Do Q\nEMC\n"),
        "{page}"
    );
    assert!(
        page.contains("/Form <</MCID 2>> BDC\nq 0.1 0 0 1 100 600 cm /PdfrsFm2 Do Q\nEMC\n"),
        "{page}"
    );
    assert!(
        page.contains("/Artifact BMC\nq 1 0 0 1 100 500 cm /PdfrsFm3 Do Q\nEMC\n"),
        "{page}"
    );
    let doc = Document::parse(&out).unwrap();
    // The elements hold the marked content instead of the widgets: an MCID
    // on their /Pg, else a marked-content reference.
    let name = object(&doc, 11);
    assert_eq!(name.get("K"), Some(&Object::Integer(1)));
    assert_eq!(print_field(&doc, &name), (b"tv".to_vec(), None));
    let check = object(&doc, 13);
    let mcr = doc.resolve_dict(check.get("K").unwrap()).unwrap();
    assert_eq!(mcr.get_name("Type"), Some(&b"MCR"[..]));
    assert_eq!(
        (mcr.get("Pg"), mcr.get("MCID")),
        (Some(&reference(5)), Some(&Object::Integer(2)))
    );
    assert_eq!(print_field(&doc, &check), (b"cb".to_vec(), Some(b"on".to_vec())));
    // The page's parent-tree array maps the new MCIDs; the widgets' keys
    // are gone.
    assert_eq!(
        parent_tree(&doc),
        [(0, Object::Array(vec![reference(9), reference(11), reference(13)]))]
    );
    assert_eq!(object(&doc, 7).get("ParentTreeNextKey"), Some(&Object::Integer(3)));
    // The text reads in order.
    assert!(page_text(&out, 0).contains("Body"));
}

#[test]
fn removing_fields_updates_the_structure() {
    let pdf = tagged_form(true);
    let doc = Document::parse(&pdf).unwrap();
    // The element left empty leaves its parent; its key leaves the tree.
    let out = form::remove(&doc, &["name"], &opts()).unwrap();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(
        object(&reread, 8).get("K"),
        Some(&Object::Array(vec![reference(9), reference(13)]))
    );
    let keys: Vec<i64> = parent_tree(&reread).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, [0, 2]);
    assert_eq!(content(&out, 0), content(&pdf, 0));
    // Every field: only the paragraph is left.
    let out = form::remove(&doc, &["name", "check", "plain"], &opts()).unwrap();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(object(&reread, 8).get("K"), Some(&reference(9)));
    // A widget drawn as nothing (hidden) is removed from the structure too.
    let out = flatten(&tagged_form_with(true, "/F 2"), &["name"]).unwrap();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(
        object(&reread, 8).get("K"),
        Some(&Object::Array(vec![reference(9), reference(13)]))
    );
}

#[test]
fn pages_without_a_parent_tree_key_get_one() {
    let pdf = tagged_form(false);
    let out = flatten(&pdf, &["name"]).unwrap();
    let doc = Document::parse(&out).unwrap();
    // The next free key (ParentTreeNextKey 3), MCID 0, at the end of the
    // tree's leaf (its /Limits now 2..3), without the widget's key 1.
    let page = doc.page(0).unwrap();
    assert_eq!(page.dict().get("StructParents"), Some(&Object::Integer(3)));
    assert_eq!(object(&doc, 7).get("ParentTreeNextKey"), Some(&Object::Integer(4)));
    assert_eq!(
        parent_tree(&doc),
        [(2, reference(13)), (3, Object::Array(vec![reference(11)]))]
    );
    assert!(content(&out, 0).contains("/Form <</MCID 0>> BDC\n"));
}

/// The keys of the ID tree, in tree order (its `/Limits` checked).
fn id_tree(doc: &Document<'_>) -> Vec<Vec<u8>> {
    let root = object(doc, 7);
    common::tree_entries(doc, root.get("IDTree").unwrap(), "Names")
        .into_iter()
        .map(|(k, _)| k.as_string().unwrap().to_vec())
        .collect()
}

#[test]
fn structure_trees_are_edited_in_place() {
    let pdf = tagged_form_with_trees();
    let doc = Document::parse(&pdf).unwrap();
    let keys = |doc: &Document<'_>| -> Vec<i64> { parent_tree(doc).into_iter().map(|(k, _)| k).collect() };

    // Removing `name`: its key leaves the first leaf, its ID the ID tree's
    // leaf; nothing else of the trees, nor the root, is rewritten.
    let appended = form::remove_appended(&doc, &["name"], &opts()).unwrap();
    for n in [61, 64] {
        assert!(rewrites(&appended, n), "object {n}");
    }
    for n in [7, 60, 62, 63] {
        assert!(!rewrites(&appended, n), "object {n}");
    }
    let out = [pdf.clone(), appended].concat();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(keys(&reread), [0, 2]);
    assert_eq!(id_tree(&reread), [b"e2".to_vec()]);
    assert_eq!(
        object(&reread, 61).get("Limits"),
        Some(&Object::Array(vec![Object::Integer(0); 2]))
    );

    // Removing `check`: the second leaf is left empty and leaves its parent.
    let appended = form::remove_appended(&doc, &["check"], &opts()).unwrap();
    for n in [60, 64] {
        assert!(rewrites(&appended, n), "object {n}");
    }
    for n in [7, 61, 62, 63] {
        assert!(!rewrites(&appended, n), "object {n}");
    }
    let out = [pdf.clone(), appended].concat();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(keys(&reread), [0, 1]);
    assert_eq!(
        object(&reread, 60).get("Kids"),
        Some(&Object::Array(vec![reference(61)]))
    );
    assert_eq!(id_tree(&reread), [b"e1".to_vec()]);

    // Both: the ID tree is left without entries.
    let out = form::remove(&doc, &["name", "check"], &opts()).unwrap();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(keys(&reread), [0]);
    assert!(id_tree(&reread).is_empty());

    // Flattening `name`: its key goes and the page's array, in the first
    // leaf, maps MCID 1 to the element, which keeps its ID.
    let appended = form::flatten_appended(&doc, &["name"], &opts()).unwrap();
    assert!(rewrites(&appended, 61));
    for n in [7, 60, 62, 63, 64] {
        assert!(!rewrites(&appended, n), "object {n}");
    }
    let out = [pdf.clone(), appended].concat();
    let reread = Document::parse(&out).unwrap();
    assert_eq!(
        parent_tree(&reread),
        [
            (0, Object::Array(vec![reference(9), reference(11)])),
            (2, reference(13))
        ]
    );
    assert_eq!(id_tree(&reread), [b"e1".to_vec(), b"e2".to_vec()]);
}

#[test]
fn direct_structure_roots() {
    // Without a document element: the emptied element leaves the root's
    // /K, so the root changes and becomes an object of its own.
    let pdf = tagged_form_direct_root(false);
    let out = form::remove(&Document::parse(&pdf).unwrap(), &["name"], &opts()).unwrap();
    let doc = Document::parse(&out).unwrap();
    let catalog = doc.catalog().unwrap();
    let Some(Object::Reference(root_id)) = catalog.get("StructTreeRoot") else {
        panic!("the root is an indirect object")
    };
    assert!(catalog.get("AcroForm").is_some(), "the catalog keeps its entries");
    let root = doc.resolve_dict(&Object::Reference(*root_id)).unwrap();
    assert_eq!(root.get("K"), Some(&Object::Array(vec![reference(9), reference(13)])));
    let keys: Vec<i64> = common::tree_entries(&doc, root.get("ParentTree").unwrap(), "Nums")
        .into_iter()
        .map(|(k, _)| k.as_i64().unwrap())
        .collect();
    assert_eq!(keys, [0, 2]);
    assert_eq!(names(&out).len(), 2);

    // With a document element, flattened: the element holds the drawing.
    let pdf = tagged_form_direct_root(true);
    let out = flatten(&pdf, &["name"]).unwrap();
    let doc = Document::parse(&out).unwrap();
    assert!(matches!(
        doc.catalog().unwrap().get("StructTreeRoot"),
        Some(Object::Reference(_))
    ));
    assert_eq!(object(&doc, 11).get("K"), Some(&Object::Integer(1)));
    assert!(content(&out, 0).contains("/Form <</MCID 1>> BDC\n"));
}

/// A one-page document with `/Rotate rotation` and two text widgets, 200 x
/// 20 at (100, 700) with the NoRotate flag and at (100, 600) without.
fn no_rotate_document(rotation: i32) -> Vec<u8> {
    let mut b = text_document(&["BT /F1 12 Tf 72 740 Td (Body) Tj ET"]);
    let ap = b.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 200 20]",
        b"0 0 1 rg 0 0 200 20 re f 1 0 0 rg 0 0 20 20 re f",
    );
    let fixed = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (fixed) /Rect [100 700 300 720] /F 20 /AP << /N {ap} 0 R >> >>"
    ));
    let turned = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (turned) /Rect [100 600 300 620] /F 4 /AP << /N {ap} 0 R >> >>"
    ));
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {rotation} \
             /Resources << /Font << /F1 3 0 R >> >> /Contents 4 0 R /Annots [{fixed} 0 R {turned} 0 R] >>"
        ),
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{fixed} 0 R {turned} 0 R] >> >>"),
    );
    b.build()
}

#[test]
fn no_rotate_widgets_stay_upright_on_rotated_pages() {
    // ISO 32000-1 12.5.3: turned back by the page's rotation about the
    // upper-left corner of the rectangle, (100, 720).
    for (rotation, fixed) in [
        (0, "1 0 0 1 100 700"),
        (90, "0 1 -1 0 120 720"),
        (180, "-1 0 0 -1 100 740"),
        (270, "0 -1 1 0 80 720"),
    ] {
        let out = flatten(&no_rotate_document(rotation), &["fixed", "turned"]).unwrap();
        let page = content(&out, 0);
        assert!(
            page.contains(&format!("q {fixed} cm /PdfrsFm1 Do Q\n")),
            "{rotation}: {page}"
        );
        assert!(
            page.contains("q 1 0 0 1 100 600 cm /PdfrsFm2 Do Q\n"),
            "{rotation}: {page}"
        );
    }
}

#[test]
fn corpus_documents_can_be_flattened() {
    // Every corpus document (private ones included): flatten the whole form,
    // and separately remove every field. Both keep the original bytes and
    // parse without repair; removing leaves the extracted text as it was,
    // flattening only adds to it. Field names and text are never printed.
    // With PDFRS_FLATTEN_OUT=<dir>, writes `<n>.pdf` and `<n>.flat.pdf` for
    // an external comparison (rendered pages should look the same).
    let out_dir = std::env::var_os("PDFRS_FLATTEN_OUT").map(std::path::PathBuf::from);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut pdfs = [dir.clone(), dir.join("private")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect::<Vec<_>>();
    pdfs.sort();
    let (mut flattened, mut removed, mut refused) = (0, 0, 0);
    for (n, path) in pdfs.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        let doc = Document::parse(&data).unwrap();
        let fields = doc.form_fields().unwrap();
        if fields.is_empty() {
            continue;
        }
        let pages = doc.page_count().unwrap();
        let before: Vec<usize> = (0..pages).map(|i| page_text(&data, i).chars().count()).collect();
        match form::flatten_all_except(&doc, &[], &opts()) {
            Ok(out) => {
                assert!(out.starts_with(&data), "document {n}");
                if let Some(dir) = &out_dir {
                    std::fs::create_dir_all(dir).unwrap();
                    std::fs::write(dir.join(format!("{n}.pdf")), &data).unwrap();
                    std::fs::write(dir.join(format!("{n}.flat.pdf")), &out).unwrap();
                }
                let reread = Document::parse(&out).unwrap();
                assert!(!reread.is_repaired(), "document {n}");
                assert_eq!(reread.page_count().unwrap(), pages, "document {n}");
                for (i, &chars) in before.iter().enumerate() {
                    assert!(page_text(&out, i).chars().count() >= chars, "document {n}, page {i}");
                }
                // What is left: signature fields and locked fields only.
                for field in reread.form_fields().unwrap() {
                    assert!(
                        field.field_type == form::FieldType::Signature,
                        "document {n}: a {:?} field is left",
                        field.field_type
                    );
                }
                flattened += 1;
            }
            Err(Error::NotPermitted(_)) => refused += 1,
            Err(Error::FormField { reason, .. }) => {
                eprintln!("document {n}: flattening refused: {reason}");
                refused += 1;
            }
            // The character is not printed: it comes from the document.
            Err(Error::MissingGlyph(_)) => {
                eprintln!("document {n}: flattening refused: a field font lacks a glyph");
                refused += 1;
            }
            Err(e) => panic!("document {n}: {e}"),
        }
        let mut seen = std::collections::HashSet::new();
        let names: Vec<&str> = fields
            .iter()
            .filter(|f| f.field_type != form::FieldType::Signature)
            .map(|f| f.name.as_str())
            .filter(|name| seen.insert(*name))
            .collect();
        match form::remove(&doc, &names, &opts()) {
            Ok(out) => {
                assert!(out.starts_with(&data), "document {n}");
                let reread = Document::parse(&out).unwrap();
                assert!(!reread.is_repaired(), "document {n}");
                assert_eq!(
                    reread.extract_text().unwrap(),
                    doc.extract_text().unwrap(),
                    "document {n}"
                );
                removed += 1;
            }
            Err(Error::NotPermitted(_)) => {}
            Err(Error::FormField { reason, .. }) => panic!("document {n}: remove: {reason}"),
            Err(e) => panic!("document {n}: remove: {e}"),
        }
    }
    eprintln!("flattened {flattened} corpus documents, removed every field of {removed}; {refused} refused");
}

/// With `PDFRS_FLATTEN_OUT=<dir>`, writes synthetic samples for external
/// checks next to the corpus ones: `900.pdf` (every field type of
/// `sample_form` filled, generated appearances) and `901.pdf` (a widget
/// rotated by `/MK /R` on a page with `/Rotate 90`), each with its
/// flattened `.flat.pdf`.
#[test]
fn write_samples() {
    let Some(dir) = std::env::var_os("PDFRS_FLATTEN_OUT").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let text = |s: &str| FieldValue::Text(s.to_owned());
    let choices = |c: &[&str]| FieldValue::Choices(c.iter().map(|s| (*s).to_owned()).collect());
    let values = [
        ("Name", text("Grace Hopper")),
        ("address.street", text("1 Main St")),
        ("address.city", text("Zurich")),
        ("agree", FieldValue::State("Yes".into())),
        ("color", FieldValue::State("Red".into())),
        ("country", choices(&["FR"])),
        ("langs", choices(&["it", "de"])),
    ];
    let mut b = text_document(&["BT /F1 12 Tf 72 740 Td (Rotated page) Tj ET"]);
    let w = b.add(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (r) /Rect [100 300 130 500] /DA (/Helv 12 Tf 0 0 1 rg) \
         /MK << /R 90 /BG [0.9 0.9 0.6] /BC [0 0 0] >> /F 4 >>",
    );
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 /Resources << /Font << /F1 3 0 R >> >> \
             /Contents 4 0 R /Annots [{w} 0 R] >>"
        ),
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{w} 0 R] >> >>"),
    );
    let rotated = b.build();
    for (n, pdf, values) in [
        (900, sample_form_with(false, false), &values[..]),
        (901, rotated, &[("r", text("Rotated field"))][..]),
    ] {
        let filled = form::fill(&Document::parse(&pdf).unwrap(), values, &FillOptions::default()).unwrap();
        let doc = Document::parse(&filled).unwrap();
        let flat = form::flatten_all_except(&doc, &[], &opts()).unwrap();
        std::fs::write(dir.join(format!("{n}.pdf")), &filled).unwrap();
        std::fs::write(dir.join(format!("{n}.flat.pdf")), &flat).unwrap();
    }
    // NoRotate: 904 (/Rotate 90), the same widget with and without the flag.
    let pdf = no_rotate_document(90);
    let flat = flatten(&pdf, &["fixed", "turned"]).unwrap();
    std::fs::write(dir.join("904.pdf"), &pdf).unwrap();
    std::fs::write(dir.join("904.flat.pdf"), &flat).unwrap();
    // Tagged: 902 (page with a parent-tree key), 903 (without), each also
    // with every field removed.
    for (n, classic) in [(902, true), (903, false)] {
        let pdf = tagged_form(classic);
        let doc = Document::parse(&pdf).unwrap();
        let flat = form::flatten_all_except(&doc, &[], &opts()).unwrap();
        let removed = form::remove(&doc, &["name", "check", "plain"], &opts()).unwrap();
        std::fs::write(dir.join(format!("{n}.pdf")), &pdf).unwrap();
        std::fs::write(dir.join(format!("{n}.flat.pdf")), &flat).unwrap();
        std::fs::write(dir.join(format!("{n}.removed.pdf")), &removed).unwrap();
    }
}
