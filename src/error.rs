//! Error types.

use std::fmt;

use crate::object::ObjId;

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced while reading a PDF.
///
/// The enum is `#[non_exhaustive]`: new variants may be added in minor
/// releases, so always include a wildcard arm when matching.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Malformed syntax at the given byte offset.
    Syntax {
        /// Byte offset (in the buffer being parsed) where the problem was found.
        offset: usize,
        /// Short description of what was expected.
        message: &'static str,
    },
    /// The input ended unexpectedly.
    UnexpectedEof,
    /// The cross-reference information is missing or unusable.
    InvalidXref(&'static str),
    /// An object had a different type than required.
    TypeMismatch {
        /// The type that was required.
        expected: &'static str,
        /// The type that was found.
        found: &'static str,
    },
    /// A required dictionary entry is missing.
    MissingKey(&'static str),
    /// A reference chain or object graph contains a cycle.
    ReferenceCycle(ObjId),
    /// A stream filter failed to decode its data.
    Filter {
        /// Name of the filter.
        filter: &'static str,
        /// What went wrong.
        message: &'static str,
    },
    /// The stream uses a filter that is not implemented.
    UnsupportedFilter(String),
    /// A PDF feature that is not supported yet.
    Unsupported(&'static str),
    /// The document is encrypted; decryption is not supported yet.
    Encrypted,
    /// A page index was out of range.
    PageOutOfRange {
        /// Requested index (zero based).
        index: usize,
        /// Number of pages in the document.
        count: usize,
    },
    /// A safety limit was exceeded (decompression size, nesting depth, ...).
    LimitExceeded(&'static str),
    /// The requested operation cannot be performed with the given input
    /// (e.g. a damaged document cannot be updated incrementally, or a
    /// signature does not fit its reserved space).
    InvalidInput(&'static str),
    /// The document's own permissions forbid the requested change (e.g. a
    /// certification signature that allows no changes, DocMDP P = 1).
    NotPermitted(&'static str),
    /// The signature would break a constraint of the signature field's seed
    /// value dictionary (`/SV`, ISO 32000-2 12.7.5.5), so signing does not
    /// take place. The message names the constraint.
    SeedValue(String),
    /// A cryptographic operation failed (key or certificate parsing,
    /// signing, timestamping...).
    Crypto(String),
    /// Reading a file failed (the message names the file and the reason).
    Io(String),
    /// The font of a signature or form-field appearance (the caller's, the
    /// field's own, or Helvetica with WinAnsiEncoding when none is given)
    /// has no glyph for this character.
    MissingGlyph(char),
    /// A value cannot be put in this form field (unknown name, wrong kind of
    /// value, longer than `/MaxLen`, not one of the options...).
    FormField {
        /// Fully qualified name of the field.
        field: String,
        /// What is wrong.
        reason: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax { offset, message } => {
                write!(f, "syntax error at byte {offset}: {message}")
            }
            Error::UnexpectedEof => f.write_str("unexpected end of input"),
            Error::InvalidXref(msg) => write!(f, "invalid cross-reference data: {msg}"),
            Error::TypeMismatch { expected, found } => {
                write!(f, "type mismatch: expected {expected}, found {found}")
            }
            Error::MissingKey(key) => write!(f, "missing required key /{key}"),
            Error::ReferenceCycle(id) => write!(f, "reference cycle involving object {id}"),
            Error::Filter { filter, message } => write!(f, "{filter}: {message}"),
            Error::UnsupportedFilter(name) => write!(f, "unsupported filter /{name}"),
            Error::Unsupported(what) => write!(f, "unsupported feature: {what}"),
            Error::Encrypted => f.write_str("encrypted documents are not supported yet"),
            Error::PageOutOfRange { index, count } => {
                write!(f, "page index {index} out of range (document has {count} pages)")
            }
            Error::LimitExceeded(what) => write!(f, "safety limit exceeded: {what}"),
            Error::InvalidInput(what) => write!(f, "invalid input: {what}"),
            Error::NotPermitted(what) => write!(f, "not permitted: {what}"),
            Error::SeedValue(what) => write!(f, "seed value constraint not met: {what}"),
            Error::Crypto(what) => write!(f, "cryptographic error: {what}"),
            Error::Io(what) => write!(f, "I/O error: {what}"),
            Error::MissingGlyph(c) => write!(f, "the font has no glyph for {c:?} (U+{:04X})", u32::from(*c)),
            Error::FormField { field, reason } => write!(f, "form field {field:?}: {reason}"),
        }
    }
}

impl std::error::Error for Error {}
