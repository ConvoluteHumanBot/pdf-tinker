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

/// Appending a blank page to real documents: the result parses without
/// repair, keeps the original bytes, has one more page (the last, blank),
/// and every existing page extracts the same text. Repaired documents are
/// skipped (they cannot be updated), and so are certified ones (refused).
#[cfg(feature = "append")]
#[test]
fn corpus_documents_get_a_blank_page() {
    use pdfrs::append::{self, AppendOptions, Source};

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
        if doc.is_repaired() {
            continue;
        }
        let updated = match append::append(&doc, &[Source::blank(595.0, 842.0)], &AppendOptions::default()) {
            Ok(updated) => updated,
            Err(pdfrs::Error::NotPermitted(_)) => continue,
            Err(e) => {
                failures.push(format!("document #{doc_index}: append failed: {e}"));
                continue;
            }
        };
        let check = || -> Result<(), String> {
            if !updated.starts_with(&data) {
                return Err("original bytes changed".into());
            }
            let new = pdfrs::Document::parse(&updated).map_err(|e| format!("does not parse: {e}"))?;
            if new.is_repaired() {
                return Err("the result needed repair".into());
            }
            let count = doc.page_count().map_err(|e| e.to_string())?;
            if new.page_count().map_err(|e| e.to_string())? != count + 1 {
                return Err("not one more page".into());
            }
            let last = new.page(count).map_err(|e| e.to_string())?;
            if last.media_box() != pdfrs::Rect::new(0.0, 0.0, 595.0, 842.0) || last.rotation() != 0 {
                return Err("the last page is not the new one".into());
            }
            let mut before = pdfrs::text::TextExtractor::new(&doc);
            let mut after = pdfrs::text::TextExtractor::new(&new);
            for page in 0..count {
                if before.page_text(page).ok() != after.page_text(page).ok() {
                    return Err(format!("text of page {page} changed"));
                }
            }
            if !after.page_text(count).map_err(|e| e.to_string())?.is_empty() {
                return Err("the new page has text".into());
            }
            Ok(())
        };
        if let Err(e) = check() {
            failures.push(format!("document #{doc_index}: {e}"));
        }
    }
    assert!(failures.is_empty(), "append failures:\n{}", failures.join("\n"));
}

/// Importing the pages of real documents: every document appended to
/// itself (in each annotation mode) and to the next document of the corpus.
/// The result parses without repair and keeps the original bytes, the
/// existing pages extract the same text and, unless annotations are
/// flattened (which draws them into the content), each imported page
/// extracts exactly like its source page. Repaired and certified targets are
/// skipped, as are repaired sources.
#[cfg(feature = "append")]
#[test]
fn corpus_documents_get_imported_pages() {
    use pdfrs::append::{self, Annotations, AppendOptions, Source};
    use pdfrs::text::TextExtractor;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("corpus");
    let mut entries = pdfs_in(&dir);
    entries.extend(pdfs_in(&dir.join("private")));
    entries.sort();
    let data: Vec<Vec<u8>> = entries.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let usable = |bytes: &[u8]| pdfrs::Document::parse(bytes).is_ok_and(|d| !d.is_repaired());

    let texts = |doc: &pdfrs::Document<'_>| -> Vec<Option<String>> {
        let mut extractor = TextExtractor::new(doc);
        (0..doc.page_count().unwrap_or(0))
            .map(|i| extractor.page_text(i).ok())
            .collect()
    };
    let mut failures = Vec::new();
    for (index, target_bytes) in data.iter().enumerate() {
        if !usable(target_bytes) {
            continue;
        }
        let target = pdfrs::Document::parse(target_bytes).unwrap();
        let target_texts = texts(&target);
        // (source index, annotation mode)
        let mut runs: Vec<(usize, Annotations)> = [Annotations::Keep, Annotations::Flatten, Annotations::Remove]
            .into_iter()
            .map(|mode| (index, mode))
            .collect();
        if let Some(next) = (index + 1..data.len()).find(|&n| usable(&data[n])) {
            runs.push((next, Annotations::Keep));
        }
        for (source_index, mode) in runs {
            let source = pdfrs::Document::parse(&data[source_index]).unwrap();
            let source_texts = texts(&source);
            let options = AppendOptions::default().with_annotations(mode);
            let label = format!("document #{index} + #{source_index} ({mode:?})");
            let updated = match append::append(&target, &[Source::document(&source)], &options) {
                Ok(updated) => updated,
                Err(pdfrs::Error::NotPermitted(_)) => break,
                Err(e) => {
                    failures.push(format!("{label}: append failed: {e}"));
                    continue;
                }
            };
            let check = || -> Result<(), String> {
                if !updated.starts_with(target_bytes) {
                    return Err("original bytes changed".into());
                }
                let new = pdfrs::Document::parse(&updated).map_err(|e| format!("does not parse: {e}"))?;
                if new.is_repaired() {
                    return Err("the result needed repair".into());
                }
                let new_texts = texts(&new);
                if new_texts.len() != target_texts.len() + source_texts.len() {
                    return Err("wrong page count".into());
                }
                let (existing, imported) = new_texts.split_at(target_texts.len());
                if let Some(page) = (0..existing.len()).find(|&p| existing[p] != target_texts[p]) {
                    return Err(format!("text of existing page {page} changed"));
                }
                if mode != Annotations::Flatten {
                    if let Some(page) = (0..imported.len()).find(|&p| imported[p] != source_texts[p]) {
                        return Err(format!("imported page {page} extracts differently"));
                    }
                }
                Ok(())
            };
            if let Err(e) = check() {
                failures.push(format!("{label}: {e}"));
            }
        }
    }
    assert!(failures.is_empty(), "import failures:\n{}", failures.join("\n"));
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
