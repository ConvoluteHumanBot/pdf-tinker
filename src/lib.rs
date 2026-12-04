//! # pdfrs
//!
//! A fast PDF library built around **operation-specific parsing strategies**:
//! each operation reads only the parts of the file it needs.
//!
//! Opening a [`Document`] reads just the cross-reference data. Objects are
//! located through it and parsed lazily, borrowing names, strings and
//! stream data directly from the input buffer (zero copy). Strategies such
//! as [`text`] extraction then walk only the objects relevant to them.
//!
//! ## Layers
//!
//! ```text
//! strategies      text (TextExtractor), ... future: signing, editing, rendering
//! content         content-stream parser + interpreter (ContentSink trait)
//! document        lazy object resolution, page tree, stream decoding
//! xref            xref tables/streams, incremental updates, repair
//! parser / lexer  zero-copy tokenizer and object parser
//! ```
//!
//! ## Example
//!
//! ```no_run
//! let bytes = std::fs::read("document.pdf")?;
//! let doc = pdfrs::Document::parse(&bytes)?;
//! println!("{} pages", doc.page_count()?);
//! # #[cfg(feature = "text")]
//! println!("{}", doc.extract_text()?);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Robustness
//!
//! Real-world PDFs are often damaged. The parser recovers from wrong
//! offsets, bad stream lengths, missing keywords and broken xref tables
//! (by scanning the file), and enforces limits on nesting depth and
//! decompressed sizes so hostile files cannot exhaust the stack or memory.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "append")]
pub mod append;
pub mod content;
// AcroForm reading and appearance streams, shared by signing and form
// filling. Appending reads the AcroForm only for DocMDP, and uses only
// `appearance::place` (drawing flattened annotations).
#[cfg(any(feature = "sign", feature = "form", feature = "append"))]
#[cfg_attr(not(any(feature = "sign", feature = "form")), allow(dead_code))]
mod acroform;
#[cfg(any(feature = "sign", feature = "form", feature = "append"))]
mod appearance;
mod document;
mod error;
// Raster images (JPEG as is, shared by signing and appending; PNG and JPEG
// decoding, resampling and encoding for appending).
mod filters;
#[cfg(feature = "form")]
pub mod form;
#[cfg(any(feature = "sign", feature = "append"))]
mod image;
// Font decoding and the content interpreter are only needed by
// content-based strategies; signing-only builds can leave them out.
#[cfg(feature = "text")]
mod font;
mod geom;
mod lexer;
mod object;
mod objstm;
mod page;
mod parser;
#[cfg(feature = "sign")]
pub mod sign;
// Widgets in the logical structure of tagged PDFs, shared by form editing
// and signing; appending adds figures.
#[cfg(any(feature = "sign", feature = "form", feature = "append"))]
#[cfg_attr(not(any(feature = "sign", feature = "form")), allow(dead_code))]
mod tagged;
#[cfg(feature = "text")]
pub mod text;
pub mod write;
mod xref;

pub use document::{Document, ParseOptions};
pub use error::{Error, Result};
pub use geom::{Matrix, Point, Rect};
pub use object::{Dict, Name, ObjId, Object, PdfString, Stream};
pub use page::Page;
