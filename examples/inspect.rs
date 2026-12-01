//! Prints the structure of a PDF relevant to text extraction, without
//! printing its text: page contents, operators, fonts, XObjects and
//! annotations. Useful to diagnose why a document yields little text.
//!
//! ```sh
//! cargo run --release --example inspect -- file.pdf
//! ```

use std::collections::BTreeMap;
use std::process::ExitCode;

use pdfrs::content::operations;
use pdfrs::text::TextExtractor;
use pdfrs::{Dict, Document, Object};

fn name(obj: Option<&Object<'_>>) -> String {
    obj.and_then(Object::as_name)
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .unwrap_or_else(|| "-".into())
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: inspect <file.pdf>");
        return ExitCode::FAILURE;
    };
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let doc = match Document::parse(&data) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let catalog = doc.catalog().unwrap_or_default();
    println!(
        "version {:?}, pages {}, AcroForm: {}",
        doc.version(),
        doc.page_count().unwrap_or(0),
        catalog.contains_key("AcroForm")
    );

    let mut extractor = TextExtractor::new(&doc);
    for page in doc.pages().flatten() {
        let i = page.index();
        let content = doc.page_content(&page);
        let spans = extractor.page_spans(i).map(|s| s.len());
        let chars: usize = extractor
            .page_spans(i)
            .map(|s| s.iter().map(|s| s.text.chars().count()).sum())
            .unwrap_or(0);
        println!(
            "\n--- page {i}: content {:?} bytes, spans {spans:?}, chars {chars}",
            content.as_ref().map(Vec::len)
        );

        if let Ok(content) = &content {
            let mut ops: BTreeMap<String, usize> = BTreeMap::new();
            for op in operations(content) {
                *ops.entry(String::from_utf8_lossy(op.operator).into_owned())
                    .or_default() += 1;
            }
            let interesting: Vec<String> = ops
                .iter()
                .filter(|(k, _)| {
                    matches!(
                        k.as_str(),
                        "BT" | "Tj" | "TJ" | "'" | "\"" | "Tf" | "Do" | "BI" | "re" | "f" | "m" | "l" | "c"
                    )
                })
                .map(|(k, v)| format!("{k}:{v}"))
                .collect();
            println!("  ops: {}", interesting.join(" "));
        }

        let resources = page.resources().cloned().unwrap_or_default();
        let sub = |key: &str| -> Dict<'_> {
            resources
                .get(key)
                .and_then(|o| doc.resolve_dict(o).ok())
                .unwrap_or_default()
        };
        for (key, value) in sub("Font").iter() {
            let Ok(font) = doc.resolve_dict(value) else { continue };
            let encoding = match font.get("Encoding").map(|e| doc.deref(e)) {
                Some(Ok(Object::Name(n))) => String::from_utf8_lossy(n.as_bytes()).into_owned(),
                Some(Ok(Object::Dictionary(d))) => format!(
                    "dict(base {}, differences {})",
                    name(d.get("BaseEncoding")),
                    d.contains_key("Differences")
                ),
                Some(Ok(Object::Stream(_))) => "embedded CMap".into(),
                _ => "-".into(),
            };
            println!(
                "  font {:?}: {} {} encoding {} ToUnicode {} Widths {}",
                key,
                name(font.get("Subtype")),
                name(font.get("BaseFont")),
                encoding,
                font.contains_key("ToUnicode"),
                font.contains_key("Widths"),
            );
        }
        for (key, value) in sub("XObject").iter() {
            let sub = doc
                .resolve_dict(value)
                .map(|d| name(d.get("Subtype")))
                .unwrap_or_default();
            println!("  xobject {key:?}: {sub}");
        }
        if let Some(Ok(Object::Array(annots))) = page.dict().get("Annots").map(|a| doc.deref(a)) {
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for a in &annots {
                if let Ok(d) = doc.resolve_dict(a) {
                    let has_ap = d.contains_key("AP");
                    *kinds
                        .entry(format!("{}{}", name(d.get("Subtype")), if has_ap { "+AP" } else { "" }))
                        .or_default() += 1;
                }
            }
            println!("  annotations: {kinds:?}");
        }
    }
    ExitCode::SUCCESS
}
