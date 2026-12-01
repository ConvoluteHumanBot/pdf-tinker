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
