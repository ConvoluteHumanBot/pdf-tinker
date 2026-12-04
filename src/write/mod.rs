//! Writing: incremental updates (ISO 32000-1, 7.5.6).
//!
//! An incremental update appends new and replaced objects, a new
//! cross-reference section and a trailer chained to the previous one with
//! `/Prev`. The original bytes are never modified, which is what keeps
//! existing digital signatures valid. The new section uses the same kind of
//! cross-reference data as the newest existing one (a classic table or a
//! cross-reference stream), as readers expect.

mod serialize;

use std::collections::{BTreeMap, HashMap};

#[cfg_attr(not(feature = "sign"), allow(unused_imports))]
pub(crate) use serialize::{name, text_string, write_object};

use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, ObjId, Object};

#[cfg_attr(not(feature = "sign"), allow(dead_code))]
enum Body<'a> {
    /// Reserved with [`IncrementalUpdate::allocate`], not set yet.
    Reserved,
    Object(Object<'a>),
    /// Pre-serialized object body (used for signature dictionaries, whose
    /// placeholders must stay at known positions).
    Raw(Vec<u8>),
}

/// Builds an incremental update of a document.
///
/// ```no_run
/// # use pdfrs::{Document, Object, write::IncrementalUpdate};
/// # let bytes = std::fs::read("in.pdf")?;
/// let doc = Document::parse(&bytes)?;
/// let mut update = IncrementalUpdate::new(&doc)?;
/// let id = update.add(Object::Integer(42));
/// let new_bytes = update.write()?; // original bytes + appended revision
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct IncrementalUpdate<'d, 'a> {
    doc: &'d Document<'a>,
    objects: BTreeMap<u32, (u16, Body<'a>)>,
    next: u32,
}

/// Result of [`IncrementalUpdate::write_appended_with_offsets`].
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) struct Written {
    /// The bytes to append to the original document: the new revision.
    pub(crate) appended: Vec<u8>,
    /// Offset of each written object's body (just after `n g obj\n`) in the
    /// updated document (original bytes included).
    pub(crate) body_offsets: HashMap<u32, usize>,
}

impl<'d, 'a> IncrementalUpdate<'d, 'a> {
    /// Starts an update. Fails for documents whose cross-reference data had
    /// to be repaired: they have no valid revision chain to append to.
    pub fn new(doc: &'d Document<'a>) -> Result<Self> {
        if doc.is_repaired() {
            return Err(Error::InvalidInput(
                "a repaired (damaged) document cannot be updated incrementally",
            ));
        }
        Ok(IncrementalUpdate {
            doc,
            objects: BTreeMap::new(),
            next: doc.next_object_number(),
        })
    }

    /// The document being updated.
    pub fn document(&self) -> &'d Document<'a> {
        self.doc
    }

    /// Reserves a new object number, to be filled with [`IncrementalUpdate::set`]
    /// (useful for objects that reference each other).
    pub fn allocate(&mut self) -> ObjId {
        let id = ObjId::new(self.next, 0);
        self.next = self.next.saturating_add(1);
        self.objects.insert(id.number, (0, Body::Reserved));
        id
    }

    /// Adds a new object and returns its id.
    pub fn add(&mut self, obj: Object<'a>) -> ObjId {
        let id = self.allocate();
        self.set(id, obj);
        id
    }

    /// Sets an object: replaces an existing object of the document (the new
    /// revision shadows the old one) or fills a reserved number.
    pub fn set(&mut self, id: ObjId, obj: Object<'a>) {
        self.objects.insert(id.number, (id.generation, Body::Object(obj)));
    }

    /// The object this update sets for `id` so far, if any (not reserved
    /// numbers or pre-serialized bodies).
    #[cfg(any(feature = "sign", feature = "form", feature = "append"))]
    pub(crate) fn pending(&self, id: ObjId) -> Option<&Object<'a>> {
        match self.objects.get(&id.number) {
            Some((generation, Body::Object(obj))) if *generation == id.generation => Some(obj),
            _ => None,
        }
    }

    /// Sets an object from pre-serialized bytes (the part between
    /// `n g obj` and `endobj`).
    #[cfg_attr(not(feature = "sign"), allow(dead_code))]
    pub(crate) fn set_raw(&mut self, id: ObjId, body: Vec<u8>) {
        self.objects.insert(id.number, (id.generation, Body::Raw(body)));
    }

    /// Writes the updated document: the original bytes followed by the new
    /// revision.
    pub fn write(&self) -> Result<Vec<u8>> {
        let appended = self.write_appended()?;
        let original = self.doc.data();
        let mut out = Vec::with_capacity(original.len() + appended.len());
        out.extend_from_slice(original);
        out.extend_from_slice(&appended);
        Ok(out)
    }

    /// Writes only the new revision: the bytes to append to the original
    /// document (e.g. to a file opened in append mode). The original bytes
    /// are not copied.
    pub fn write_appended(&self) -> Result<Vec<u8>> {
        Ok(self.write_appended_with_offsets()?.appended)
    }

    pub(crate) fn write_appended_with_offsets(&self) -> Result<Written> {
        let newest = self
            .doc
            .newest_section()
            .ok_or(Error::InvalidInput("document has no cross-reference chain"))?;
        let original = self.doc.data();
        let base = original.len();
        let mut out = Vec::with_capacity(4096);
        if !matches!(original.last(), Some(b'\n' | b'\r')) {
            out.push(b'\n');
        }

        let mut offsets: BTreeMap<u32, (usize, u16)> = BTreeMap::new();
        let mut body_offsets = HashMap::new();
        for (&number, (generation, body)) in &self.objects {
            offsets.insert(number, (base + out.len(), *generation));
            out.extend_from_slice(format!("{number} {generation} obj\n").as_bytes());
            body_offsets.insert(number, base + out.len());
            match body {
                Body::Reserved => {
                    return Err(Error::InvalidInput("an allocated object number was never set"));
                }
                Body::Object(obj) => write_object(&mut out, obj),
                Body::Raw(bytes) => out.extend_from_slice(bytes),
            }
            out.extend_from_slice(b"\nendobj\n");
        }

        let mut trailer = Dict::new();
        for key in ["Root", "Info", "ID"] {
            if let Some(value) = self.doc.trailer().get(key) {
                trailer.insert(Name::new(key.as_bytes().to_vec()), value.clone());
            }
        }
        trailer.insert(Name::new(&b"Prev"[..]), Object::Integer(newest.offset as i64));

        let xref_offset = base + out.len();
        if newest.is_stream {
            let xref_number = self.next;
            offsets.insert(xref_number, (xref_offset, 0));
            write_xref_stream(&mut out, xref_number, &offsets, trailer);
        } else {
            trailer.insert(Name::new(&b"Size"[..]), Object::Integer(i64::from(self.next)));
            write_xref_table(&mut out, &offsets, &trailer);
        }
        out.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
        Ok(Written {
            appended: out,
            body_offsets,
        })
    }
}

/// Groups sorted object numbers into runs of consecutive numbers.
fn runs(numbers: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for n in numbers {
        match runs.last_mut() {
            Some((start, count)) if *start + *count == n => *count += 1,
            _ => runs.push((n, 1)),
        }
    }
    runs
}

/// Writes a cross-reference table. It starts with the entry of object 0, the
/// head of the free list (ISO 32000-1 7.5.4), in a subsection of its own:
/// not required in an update section, but common, and strict readers
/// (pypdf) warn about a table whose first subsection doesn't start at 0.
fn write_xref_table(out: &mut Vec<u8>, offsets: &BTreeMap<u32, (usize, u16)>, trailer: &Dict<'_>) {
    out.extend_from_slice(b"xref\n0 1\n0000000000 65535 f\r\n");
    for (start, count) in runs(offsets.keys().copied()) {
        out.extend_from_slice(format!("{start} {count}\n").as_bytes());
        for n in start..start + count {
            let (offset, generation) = offsets[&n];
            out.extend_from_slice(format!("{offset:010} {generation:05} n\r\n").as_bytes());
        }
    }
    out.extend_from_slice(b"trailer\n");
    serialize::write_dict(out, trailer, None);
    out.push(b'\n');
}

/// Writes an uncompressed cross-reference stream as object `number`.
fn write_xref_stream(out: &mut Vec<u8>, number: u32, offsets: &BTreeMap<u32, (usize, u16)>, mut dict: Dict<'_>) {
    let max_offset = offsets.values().map(|&(o, _)| o).max().unwrap_or(0);
    let width = (1..=8).find(|w| (max_offset as u128) < 1u128 << (8 * w)).unwrap_or(8);
    let mut data = Vec::with_capacity(offsets.len() * (3 + width));
    for &(offset, generation) in offsets.values() {
        data.push(1);
        data.extend_from_slice(&(offset as u64).to_be_bytes()[8 - width..]);
        data.extend_from_slice(&generation.to_be_bytes());
    }
    let index: Vec<Object<'_>> = runs(offsets.keys().copied())
        .into_iter()
        .flat_map(|(s, c)| [Object::Integer(i64::from(s)), Object::Integer(i64::from(c))])
        .collect();
    let int = |v: usize| Object::Integer(v as i64);
    dict.insert(Name::new(&b"Type"[..]), name("XRef"));
    dict.insert(Name::new(&b"Size"[..]), Object::Integer(i64::from(number) + 1));
    dict.insert(Name::new(&b"Index"[..]), Object::Array(index));
    dict.insert(Name::new(&b"W"[..]), Object::Array(vec![int(1), int(width), int(2)]));
    out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
    serialize::write_dict(out, &dict, Some(data.len()));
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(&data);
    out.extend_from_slice(b"\nendstream\nendobj\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_start_with_the_free_list_head() {
        let offsets = BTreeMap::from([(5, (100, 0)), (6, (200, 0)), (9, (300, 1))]);
        let mut out = Vec::new();
        write_xref_table(&mut out, &offsets, &Dict::new());
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with(
            "xref\n0 1\n0000000000 65535 f\r\n5 2\n0000000100 00000 n\r\n0000000200 00000 n\r\n\
             9 1\n0000000300 00001 n\r\ntrailer\n"
        ));
    }

    #[test]
    fn runs_of_consecutive_numbers() {
        assert_eq!(runs([3, 4, 5, 9, 10, 20].into_iter()), vec![(3, 3), (9, 2), (20, 1)]);
        assert!(runs(std::iter::empty()).is_empty());
    }
}
