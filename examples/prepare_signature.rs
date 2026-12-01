//! Prepares a signature field on a document and writes the result, with the
//! signature value left empty (zero-filled placeholder). Useful to inspect
//! the structure in a viewer; no cryptographic signature is produced.
//!
//! ```sh
//! cargo run --release --example prepare_signature -- in.pdf out.pdf [page] [x0 y0 x1 y1]
//! ```

use std::io::Write;
use std::process::ExitCode;

use pdfrs::sign::{self, SignOptions};
use pdfrs::{Document, Rect};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(input), Some(output)) = (args.first(), args.get(1)) else {
        eprintln!("usage: prepare_signature <in.pdf> <out.pdf> [page] [x0 y0 x1 y1]");
        return ExitCode::FAILURE;
    };
    let mut options = SignOptions::default().with_reason("Prepared by pdfrs (unsigned placeholder)");
    if let Some(page) = args.get(2).and_then(|p| p.parse().ok()) {
        options = options.with_page(page);
    }
    let coords: Vec<f64> = args.iter().skip(3).filter_map(|v| v.parse().ok()).collect();
    if let [x0, y0, x1, y1] = coords[..] {
        options = options.with_rect(Rect::new(x0, y0, x1, y1));
    }

    let result = std::fs::read(input).map_err(|e| e.to_string()).and_then(|data| {
        let doc = Document::parse(&data).map_err(|e| e.to_string())?;
        let prepared = sign::prepare(&doc, &options).map_err(|e| e.to_string())?;
        eprintln!(
            "field {:?}, byte range {:?}, {} bytes reserved",
            prepared.field_name(),
            prepared.byte_range(),
            prepared.capacity()
        );
        // The original bytes followed by the new revision, without joining them in memory.
        let mut file = std::fs::File::create(output).map_err(|e| e.to_string())?;
        file.write_all(prepared.original())
            .and_then(|()| file.write_all(prepared.appended()))
            .map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{input}: {e}");
            ExitCode::FAILURE
        }
    }
}
