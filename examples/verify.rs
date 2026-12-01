//! Verifies the signatures of a PDF and prints a summary per signature.
//!
//! ```sh
//! cargo run --release --features pades --example verify -- file.pdf
//! ```

use std::process::ExitCode;

use pdfrs::Document;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: verify <file.pdf>");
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
    let signatures = match doc.signatures() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if signatures.is_empty() {
        println!("no signature fields");
    }
    let mut all_intact = true;
    for sig in signatures {
        if !sig.signed {
            println!("{}: empty signature field", sig.field_name);
            continue;
        }
        match pdfrs::sign::pades::verify(doc.data(), &sig) {
            Ok(r) => {
                all_intact &= r.is_intact();
                println!(
                    "{}: {} | intact={} digest={} signature={} coverage={:?} timestamp={} signer={}",
                    sig.field_name,
                    sig.sub_filter.as_deref().unwrap_or("?"),
                    r.is_intact(),
                    r.digest_matches,
                    r.signature_valid,
                    r.coverage,
                    r.timestamp
                        .as_ref()
                        .map_or("none".to_owned(), |t| format!("valid={}", t.valid)),
                    r.signer.as_ref().map_or("?".to_owned(), |c| c.subject()),
                );
                for p in &r.problems {
                    println!("    - {p}");
                }
            }
            Err(e) => {
                all_intact = false;
                println!("{}: cannot verify: {e}", sig.field_name);
            }
        }
    }
    if all_intact {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
