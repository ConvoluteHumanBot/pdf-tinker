//! Prints the text of a PDF.
//!
//! ```sh
//! cargo run --release --example extract -- file.pdf [--stream-order] [--spans]
//! ```

use std::process::ExitCode;

use pdfrs::Document;
use pdfrs::text::{ReadingOrder, TextExtractor, TextOptions};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: extract <file.pdf> [--stream-order] [--spans]");
        return ExitCode::FAILURE;
    };
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let start = std::time::Instant::now();
    let doc = match Document::parse(&data) {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut options = TextOptions::default();
    if args.iter().any(|a| a == "--stream-order") {
        options = options.with_reading_order(ReadingOrder::ContentStream);
    }
    let spans = args.iter().any(|a| a == "--spans");
    let mut extractor = TextExtractor::with_options(&doc, options);
    let pages = doc.page_count().unwrap_or(0);

    for i in 0..pages {
        if spans {
            match extractor.page_spans(i) {
                Ok(spans) => {
                    for s in spans {
                        let b = s.bbox;
                        println!(
                            "p{i} [{:.1} {:.1} {:.1} {:.1}] {:.1}pt {:?}",
                            b.x0, b.y0, b.x1, b.y1, s.font_size, s.text
                        );
                    }
                }
                Err(e) => eprintln!("page {i}: {e}"),
            }
        } else {
            match extractor.page_text(i) {
                Ok(text) => println!("{text}\n\x0C"),
                Err(e) => eprintln!("page {i}: {e}"),
            }
        }
    }
    eprintln!("{pages} pages in {:.1?}", start.elapsed());
    ExitCode::SUCCESS
}
