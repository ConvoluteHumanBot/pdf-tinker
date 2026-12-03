//! Verifies the signatures of a PDF and prints a summary per signature.
//! With trust roots, also validates the certificates (chain, revocation).
//!
//! ```sh
//! cargo run --release --features pades --example verify -- file.pdf
//! cargo run --release --features pades --example verify -- file.pdf --trust roots.pem [--revocation if-available]
//! ```
//!
//! Options:
//! - `--trust <file.pem>`: trust the certificates of a PEM file (repeatable).
//! - `--revocation required|if-available|off`: how missing revocation data
//!   counts (default `required`).
//! - `--trust-embedded-roots`: also trust every self-signed certificate
//!   found in the document's signatures. **For testing only**: anyone can
//!   embed a self-signed certificate, so this proves nothing about who
//!   signed.

use std::process::ExitCode;

use pdfrs::Document;
use pdfrs::sign::pades::{
    Certificate, RevocationChecking, RevocationStatus, TrustReport, ValidationContext, VerificationReport,
};

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut roots: Vec<Certificate> = Vec::new();
    let mut checking = RevocationChecking::Required;
    let mut embedded_roots = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--trust" => {
                let file = args.next().ok_or("--trust needs a file")?;
                roots.extend(Certificate::from_pem(&std::fs::read_to_string(&file)?)?);
            }
            "--revocation" => {
                checking = match args.next().as_deref() {
                    Some("required") => RevocationChecking::Required,
                    Some("if-available") => RevocationChecking::IfAvailable,
                    Some("off") => RevocationChecking::Off,
                    _ => return Err("--revocation needs required, if-available or off".into()),
                }
            }
            "--trust-embedded-roots" => embedded_roots = true,
            _ => path = Some(arg),
        }
    }
    let path =
        path.ok_or("usage: verify <file.pdf> [--trust roots.pem] [--revocation mode] [--trust-embedded-roots]")?;
    let data = std::fs::read(&path)?;
    let doc = Document::parse(&data)?;

    let validating = !roots.is_empty() || embedded_roots;
    let results = if validating {
        if embedded_roots {
            for (_, report) in doc.verify_signatures()? {
                let ts = report.timestamp.and_then(|t| t.authority);
                roots.extend(
                    report
                        .certificates
                        .into_iter()
                        .chain(ts)
                        .filter(|c| c.subject() == c.issuer()),
                );
            }
        }
        let context = ValidationContext::new()
            .with_trust_roots(roots)
            .with_revocation_checking(checking);
        doc.validate_signatures(&context)?
    } else {
        doc.verify_signatures()?
    };
    if doc.signatures()?.is_empty() {
        println!("no signature fields");
    }
    let mut all_ok = true;
    for (sig, r) in results {
        all_ok &= if validating { r.is_trusted() } else { r.is_intact() };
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
        print_trust(&r);
    }
    Ok(all_ok)
}

fn print_trust(r: &VerificationReport) {
    let show = |label: &str, t: &TrustReport| {
        let when = if t.time_from_timestamp {
            "timestamp time"
        } else {
            "current time"
        };
        println!("    {label}: {:?} (checked at the {when})", t.status);
        for c in &t.chain {
            let revocation = match &c.revocation {
                RevocationStatus::Good { source } => format!("good ({:?}, {:?})", source.kind, source.origin),
                RevocationStatus::Revoked { reason, source, .. } => {
                    format!("REVOKED {reason:?} ({:?}, {:?})", source.kind, source.origin)
                }
                RevocationStatus::Unknown => "unknown".into(),
                _ => "not checked".into(),
            };
            println!("      {} [{revocation}]", c.certificate.subject());
        }
        for issue in &t.issues {
            println!("      ! {issue}");
        }
    };
    if let Some(t) = &r.trust {
        show("trust", t);
    }
    if let Some(t) = r.timestamp.as_ref().and_then(|t| t.trust.as_ref()) {
        if r.trust.as_ref() != Some(t) {
            show("timestamp authority trust", t);
        }
    }
}
