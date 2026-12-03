//! Golden-file regression tests over real-world PDFs.
//!
//! For every `tests/corpus/<name>.pdf` there must be a `<name>.txt` with
//! the expected extracted text. Any change in output fails the test, so
//! improvements are reviewed explicitly:
//!
//! ```text
//! PDFRS_BLESS=1 cargo test --test corpus   # (re)write expected files
//! git diff tests/corpus                     # review the changes
//! ```
//!
//! On a mismatch the new output is written to `<name>.actual.txt`
//! (gitignored) so it can be compared with any diff tool before blessing.
//!
//! `tests/corpus/private/` works the same way but is gitignored: use it for
//! documents that must not be committed.

use std::path::{Path, PathBuf};

fn pdfs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    read.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
        .collect()
}

#[test]
fn corpus_matches_expected_text() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("corpus");
    assert!(dir.is_dir(), "tests/corpus exists");
    let bless = std::env::var_os("PDFRS_BLESS").is_some();
    let mut entries = pdfs_in(&dir);
    entries.extend(pdfs_in(&dir.join("private")));
    entries.sort();

    let mut failures = Vec::new();
    for pdf_path in entries {
        let data = std::fs::read(&pdf_path).unwrap();
        let actual = match pdfrs::Document::parse(&data).and_then(|d| d.extract_text()) {
            Ok(text) => text,
            Err(e) => format!("<error: {e}>"),
        };
        let expected_path = pdf_path.with_extension("txt");
        if bless {
            std::fs::write(&expected_path, &actual).unwrap();
            continue;
        }
        let actual_path = pdf_path.with_extension("actual.txt");
        match std::fs::read_to_string(&expected_path) {
            Ok(expected) if expected.replace("\r\n", "\n") == actual => {
                let _ = std::fs::remove_file(&actual_path);
            }
            Ok(_) => {
                // Keep the new output next to the expected one for review.
                std::fs::write(&actual_path, &actual).unwrap();
                failures.push(format!(
                    "{}: output changed (new output in {})",
                    pdf_path.display(),
                    actual_path.display()
                ));
            }
            Err(_) => failures.push(format!(
                "{}: missing expected .txt (run with PDFRS_BLESS=1)",
                pdf_path.display()
            )),
        }
    }
    assert!(failures.is_empty(), "corpus regressions:\n{}", failures.join("\n"));
}

/// Signing real documents: the signed file parses, keeps the original bytes,
/// carries a signature covering the whole file, and extracts the same text.
/// Repaired (damaged) documents are skipped: they cannot be updated.
#[cfg(feature = "sign")]
#[test]
fn corpus_documents_can_be_signed() {
    use pdfrs::sign::{Coverage, SignOptions, SignedData};

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("corpus");
    let mut entries = pdfs_in(&dir);
    entries.extend(pdfs_in(&dir.join("private")));
    entries.sort();

    let signer = |data: &SignedData<'_>| Ok(data.len().to_be_bytes().to_vec());
    let mut failures = Vec::new();
    for (doc_index, pdf_path) in entries.iter().enumerate() {
        let data = std::fs::read(pdf_path).unwrap();
        let Ok(doc) = pdfrs::Document::parse(&data) else {
            continue;
        };
        if doc.is_repaired() {
            continue;
        }
        let before = doc.extract_text().ok();
        let existing = doc.signatures().map(|s| s.len()).unwrap_or(0);
        // Invisible, and visible (in tagged documents the widget joins the
        // logical structure).
        let invisible = SignOptions::default().with_reserved_size(64);
        let visible = invisible
            .clone()
            .with_rect(pdfrs::Rect::new(20.0, 20.0, 120.0, 50.0))
            .with_tooltip("Signature");
        for (kind, options) in [("invisible", &invisible), ("visible", &visible)] {
            let signed = match pdfrs::sign::sign(&doc, options, &signer) {
                Ok(s) => s,
                Err(e) => {
                    failures.push(format!("document #{doc_index}: {kind} signing failed: {e}"));
                    continue;
                }
            };
            let check = || -> Result<(), String> {
                if !signed.starts_with(&data) {
                    return Err("original bytes changed".into());
                }
                let doc = pdfrs::Document::parse(&signed).map_err(|e| format!("does not parse: {e}"))?;
                if doc.is_repaired() {
                    return Err("signed file needed repair".into());
                }
                let sigs = doc.signatures().map_err(|e| e.to_string())?;
                if sigs.len() != existing + 1 {
                    return Err(format!("{} signatures, expected {}", sigs.len(), existing + 1));
                }
                if sigs.last().map(|s| s.coverage) != Some(Coverage::WholeDocument) {
                    return Err("new signature does not cover the whole file".into());
                }
                if doc.extract_text().ok() != before {
                    return Err("extracted text changed".into());
                }
                Ok(())
            };
            if let Err(e) = check() {
                failures.push(format!("document #{doc_index}, {kind}: {e}"));
            }
        }
    }
    assert!(failures.is_empty(), "signing failures:\n{}", failures.join("\n"));
}

/// Invariant over real documents: words of a page's extracted text can be
/// found by search on that page, with a non-empty box. Failure messages
/// report positions only, never document text (the corpus may be private).
#[test]
fn corpus_search_finds_extracted_words() {
    use pdfrs::text::{SearchOptions, TextExtractor};

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("corpus");
    let mut entries = pdfs_in(&dir);
    entries.extend(pdfs_in(&dir.join("private")));
    entries.sort();

    let mut failures = Vec::new();
    for (doc_index, pdf_path) in entries.iter().enumerate() {
        let data = std::fs::read(pdf_path).unwrap();
        let Ok(doc) = pdfrs::Document::parse(&data) else {
            continue;
        };
        let mut extractor = TextExtractor::new(&doc);
        for page in 0..doc.page_count().unwrap_or(0) {
            let Ok(text) = extractor.page_text(page) else { continue };
            let mut words: Vec<&str> = text
                .split_whitespace()
                .filter(|w| w.chars().count() >= 3 && w.chars().all(char::is_alphanumeric))
                .collect();
            words.sort_unstable();
            words.dedup();
            // Up to 12 words spread over the page's vocabulary.
            let step = (words.len() / 12).max(1);
            for (word_index, word) in words.iter().step_by(step).take(12).enumerate() {
                let matches = extractor.search_page(page, word, &SearchOptions::default()).unwrap();
                let ok = !matches.is_empty()
                    && matches.iter().all(|m| {
                        m.text.to_lowercase() == word.to_lowercase() && m.bbox.width() > 0.0 && m.bbox.height() > 0.0
                    });
                if !ok {
                    failures.push(format!(
                        "document #{doc_index}, page {page}, sampled word #{word_index}: {} match(es), none valid",
                        matches.len()
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "search inconsistencies:\n{}", failures.join("\n"));
}
