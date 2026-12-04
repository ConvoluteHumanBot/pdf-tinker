//! Lazy document access: objects are located through the xref table and
//! parsed only when requested.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{Error, Result};
use crate::filters;
use crate::geom::Rect;
use crate::object::{Dict, ObjId, Object, Stream};
use crate::objstm::ObjectStream;
use crate::page::Page;
use crate::parser::Parser;
use crate::xref::{self, Xref, XrefEntry};

/// Options controlling how a document is parsed.
///
/// The struct is `#[non_exhaustive]`: construct it with
/// [`ParseOptions::default`] and the `with_*` methods.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ParseOptions {
    /// Maximum size in bytes of a single decoded stream (protects against
    /// decompression bombs). Default: 256 MiB.
    pub max_decoded_stream_size: usize,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            max_decoded_stream_size: 256 * 1024 * 1024,
        }
    }
}

impl ParseOptions {
    /// Sets [`ParseOptions::max_decoded_stream_size`].
    pub fn with_max_decoded_stream_size(mut self, bytes: usize) -> Self {
        self.max_decoded_stream_size = bytes;
        self
    }
}

/// Maximum length of a reference chain (`1 0 R` -> `2 0 R` -> ...).
const MAX_REFERENCE_CHAIN: usize = 32;
/// Maximum number of pages collected (protects against hostile page trees).
pub(crate) const MAX_PAGES: usize = 1_000_000;

/// A parsed PDF document borrowing its bytes.
///
/// Opening a document only reads the cross-reference data; objects are
/// parsed on demand. Keep the byte buffer alive for as long as the document
/// (and any objects borrowed from it) is in use.
///
/// `Document` is `Send + Sync`: pages can be processed in parallel.
pub struct Document<'a> {
    data: &'a [u8],
    xref: Xref<'a>,
    /// Reconstructed xref, built lazily if a lookup through the regular one fails.
    repaired: OnceLock<Option<Xref<'a>>>,
    object_streams: Mutex<HashMap<u32, Arc<ObjectStream>>>,
    pages: OnceLock<std::result::Result<Vec<PageNode<'a>>, Error>>,
    options: ParseOptions,
}

impl std::fmt::Debug for Document<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("len", &self.data.len())
            .field("objects", &self.xref.entries.len())
            .finish_non_exhaustive()
    }
}

/// A leaf of the page tree, with inherited attributes already applied.
#[derive(Debug, Clone)]
struct PageNode<'a> {
    id: Option<ObjId>,
    dict: Dict<'a>,
    resources: Option<Object<'a>>,
    media_box: Option<Object<'a>>,
    crop_box: Option<Object<'a>>,
    rotate: Option<Object<'a>>,
}

impl<'a> Document<'a> {
    /// Parses a document with default options.
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        Self::parse_with(data, ParseOptions::default())
    }

    /// Parses a document with custom options.
    pub fn parse_with(data: &'a [u8], options: ParseOptions) -> Result<Self> {
        let limit = options.max_decoded_stream_size;
        let (xref, repaired) = match xref::load(data, limit) {
            Ok(x) if x.trailer.contains_key("Root") => (x, false),
            _ => (xref::reconstruct(data, limit)?, true),
        };
        let mut doc = Document {
            data,
            xref,
            repaired: OnceLock::new(),
            object_streams: Mutex::new(HashMap::new()),
            pages: OnceLock::new(),
            options,
        };
        doc.check_encryption()?;
        if doc.catalog().is_err() && !repaired {
            // The xref table looked fine but points to garbage.
            doc.xref = xref::reconstruct(data, limit)?;
            doc.object_streams = Mutex::new(HashMap::new());
            doc.check_encryption()?;
        }
        doc.catalog()?;
        Ok(doc)
    }

    fn check_encryption(&self) -> Result<()> {
        if self.xref.trailer.get("Encrypt").is_some_and(|e| !e.is_null()) {
            return Err(Error::Encrypted);
        }
        Ok(())
    }

    /// The raw bytes of the document.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// The parse options in effect.
    pub fn options(&self) -> &ParseOptions {
        &self.options
    }

    /// The trailer dictionary (merged across incremental updates).
    pub fn trailer(&self) -> &Dict<'a> {
        &self.xref.trailer
    }

    /// `true` if the cross-reference data was damaged and had to be rebuilt
    /// by scanning the file. Such documents can be read but not updated
    /// incrementally (there is no valid revision chain to append to).
    pub fn is_repaired(&self) -> bool {
        self.xref.newest.is_none()
    }

    /// The newest cross-reference section (`None` if repaired).
    pub(crate) fn newest_section(&self) -> Option<crate::xref::NewestSection> {
        self.xref.newest
    }

    /// The first object number not used by the document: the larger of the
    /// trailer's `/Size` and the highest object number in use, plus one.
    pub(crate) fn next_object_number(&self) -> u32 {
        let size = self
            .trailer()
            .get_i64("Size")
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(0);
        let max_used = self.xref.entries.keys().max().map_or(0, |m| m.saturating_add(1));
        size.max(max_used).max(1)
    }

    /// The PDF version from the file header (e.g. `"1.7"`), if present.
    pub fn version(&self) -> Option<&'a str> {
        let head = &self.data[..self.data.len().min(1024)];
        let at = crate::lexer::find(head, b"%PDF-")? + 5;
        let end = head[at..]
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b'.'))
            .map_or(head.len(), |e| at + e);
        std::str::from_utf8(&head[at..end]).ok().filter(|s| !s.is_empty())
    }

    /// The document catalog (`/Root`).
    pub fn catalog(&self) -> Result<Dict<'a>> {
        let root = self.trailer().get("Root").ok_or(Error::MissingKey("Root"))?;
        self.resolve_dict(root)
    }

    /// Loads an indirect object. References to objects that do not exist
    /// resolve to `null`, as required by the specification.
    pub fn resolve(&self, id: ObjId) -> Result<Object<'a>> {
        match self.resolve_in(&self.xref, id) {
            Ok(obj) => Ok(obj),
            Err(err) => match self.repaired_xref() {
                Some(rep) => self.resolve_in(rep, id).map_err(|_| err),
                None => Err(err),
            },
        }
    }

    /// Follows references until a direct object is reached.
    pub fn deref(&self, obj: &Object<'a>) -> Result<Object<'a>> {
        let mut current = match obj {
            Object::Reference(id) => self.resolve(*id)?,
            other => return Ok(other.clone()),
        };
        for _ in 0..MAX_REFERENCE_CHAIN {
            match current {
                Object::Reference(id) => current = self.resolve(id)?,
                other => return Ok(other),
            }
        }
        Err(Error::ReferenceCycle(obj.as_reference().unwrap_or(ObjId::new(0, 0))))
    }

    /// Resolves `obj` and requires a dictionary (a stream's dictionary is accepted).
    pub fn resolve_dict(&self, obj: &Object<'a>) -> Result<Dict<'a>> {
        match self.deref(obj)? {
            Object::Dictionary(d) => Ok(d),
            Object::Stream(s) => Ok(s.dict),
            other => Err(Error::TypeMismatch {
                expected: "dictionary",
                found: other.type_name(),
            }),
        }
    }

    /// Decodes a stream's data by applying its filters.
    pub fn decode_stream<'s>(&self, stream: &'s Stream<'a>) -> Result<Cow<'s, [u8]>> {
        let filter = stream.dict.get("Filter").map(|f| self.deref_deep(f)).transpose()?;
        let parms = stream.dict.get("DecodeParms").map(|p| self.deref_deep(p)).transpose()?;
        filters::decode(
            &stream.data,
            filter.as_ref(),
            parms.as_ref(),
            self.options.max_decoded_stream_size,
        )
    }

    /// Resolves an object and the direct elements of an array (one level).
    fn deref_deep(&self, obj: &Object<'a>) -> Result<Object<'a>> {
        match self.deref(obj)? {
            Object::Array(items) => Ok(Object::Array(
                items.iter().map(|i| self.deref(i)).collect::<Result<_>>()?,
            )),
            other => Ok(other),
        }
    }

    fn repaired_xref(&self) -> Option<&Xref<'a>> {
        self.repaired
            .get_or_init(|| xref::reconstruct(self.data, self.options.max_decoded_stream_size).ok())
            .as_ref()
    }

    fn resolve_in(&self, xref: &Xref<'a>, id: ObjId) -> Result<Object<'a>> {
        match xref.entries.get(&id.number) {
            None | Some(XrefEntry::Free) => Ok(Object::Null),
            Some(&XrefEntry::Offset { offset }) => {
                let resolve_length = |lid: ObjId| self.resolve_length(xref, lid);
                let (found, obj) = Parser::at(self.data, offset).parse_indirect_object(&resolve_length)?;
                if found.number != id.number {
                    return Err(Error::Syntax {
                        offset,
                        message: "object number mismatch",
                    });
                }
                Ok(obj)
            }
            Some(&XrefEntry::Compressed { stream, index }) => {
                let os = self.object_stream(xref, stream)?;
                os.object(index as usize, id.number)
            }
        }
    }

    /// Resolves an indirect `/Length`. Only uncompressed integer objects are
    /// followed, which rules out recursion through object streams.
    fn resolve_length(&self, xref: &Xref<'a>, id: ObjId) -> Option<i64> {
        let Some(&XrefEntry::Offset { offset }) = xref.entries.get(&id.number) else {
            return None;
        };
        let (found, obj) = Parser::at(self.data, offset).parse_indirect_object(&|_| None).ok()?;
        (found.number == id.number).then(|| obj.as_i64()).flatten()
    }

    fn object_stream(&self, xref: &Xref<'a>, number: u32) -> Result<Arc<ObjectStream>> {
        if let Some(os) = self.lock_streams().get(&number) {
            return Ok(Arc::clone(os));
        }
        let Some(&XrefEntry::Offset { offset }) = xref.entries.get(&number) else {
            return Err(Error::InvalidXref("object stream is not an uncompressed object"));
        };
        let resolve_length = |lid: ObjId| self.resolve_length(xref, lid);
        let (_, obj) = Parser::at(self.data, offset).parse_indirect_object(&resolve_length)?;
        let Object::Stream(stream) = obj else {
            return Err(Error::TypeMismatch {
                expected: "object stream",
                found: obj.type_name(),
            });
        };
        let decoded = self.decode_stream(&stream)?.into_owned();
        let os = Arc::new(ObjectStream::parse(decoded, &stream.dict)?);
        self.lock_streams().insert(number, Arc::clone(&os));
        Ok(os)
    }

    fn lock_streams(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<ObjectStream>>> {
        // A panic while holding the lock cannot leave the cache inconsistent.
        self.object_streams.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ----------------------------------------------------------------- pages

    fn page_nodes(&self) -> Result<&[PageNode<'a>]> {
        self.pages
            .get_or_init(|| self.collect_pages())
            .as_deref()
            .map_err(Clone::clone)
    }

    /// Walks the page tree depth-first, applying inheritable attributes.
    fn collect_pages(&self) -> Result<Vec<PageNode<'a>>> {
        let catalog = self.catalog()?;
        let root = catalog.get("Pages").ok_or(Error::MissingKey("Pages"))?.clone();

        #[derive(Clone, Default)]
        struct Inherited<'a> {
            resources: Option<Object<'a>>,
            media_box: Option<Object<'a>>,
            crop_box: Option<Object<'a>>,
            rotate: Option<Object<'a>>,
        }

        let mut pages = Vec::new();
        let mut visited = HashSet::new();
        let mut stack = vec![(root, Inherited::default())];
        while let Some((node, inherited)) = stack.pop() {
            let id = node.as_reference();
            if let Some(id) = id {
                if !visited.insert(id) {
                    continue; // Cycle or shared node: visit once.
                }
            }
            let Ok(dict) = self.resolve_dict(&node) else {
                continue; // Broken node: skip it rather than fail the document.
            };
            let pick = |key: &str, parent: &Option<Object<'a>>| dict.get(key).cloned().or_else(|| parent.clone());
            let attrs = Inherited {
                resources: pick("Resources", &inherited.resources),
                media_box: pick("MediaBox", &inherited.media_box),
                crop_box: pick("CropBox", &inherited.crop_box),
                rotate: pick("Rotate", &inherited.rotate),
            };
            let kids = match dict.get("Kids") {
                Some(k) if dict.type_name() != Some(b"Page") => self.deref(k).ok(),
                _ => None,
            };
            match kids {
                Some(Object::Array(kids)) => {
                    for kid in kids.into_iter().rev() {
                        stack.push((kid, attrs.clone()));
                    }
                }
                _ => {
                    if pages.len() >= MAX_PAGES {
                        return Err(Error::LimitExceeded("page count"));
                    }
                    pages.push(PageNode {
                        id,
                        dict,
                        resources: attrs.resources,
                        media_box: attrs.media_box,
                        crop_box: attrs.crop_box,
                        rotate: attrs.rotate,
                    });
                }
            }
        }
        Ok(pages)
    }

    /// Number of pages.
    pub fn page_count(&self) -> Result<usize> {
        Ok(self.page_nodes()?.len())
    }

    /// The page at `index` (zero based).
    pub fn page(&self, index: usize) -> Result<Page<'a>> {
        let nodes = self.page_nodes()?;
        let node = nodes.get(index).ok_or(Error::PageOutOfRange {
            index,
            count: nodes.len(),
        })?;
        let resources = match &node.resources {
            Some(r) => self.resolve_dict(r).ok(),
            None => None,
        };
        let rect = |obj: &Option<Object<'a>>| -> Option<Rect> {
            let arr = self.deref_deep(obj.as_ref()?).ok()?;
            let nums: Vec<f64> = arr.as_array()?.iter().filter_map(Object::as_f64).collect();
            match nums[..] {
                [a, b, c, d] => Some(Rect::new(a, b, c, d)),
                _ => None,
            }
        };
        let media_box = rect(&node.media_box).unwrap_or(Rect::new(0.0, 0.0, 612.0, 792.0));
        let crop_box = rect(&node.crop_box).unwrap_or(media_box);
        let rotation = node
            .rotate
            .as_ref()
            .and_then(|r| self.deref(r).ok())
            .and_then(|r| r.as_i64())
            .map_or(0, |r| (r.rem_euclid(360) / 90 * 90) as i32);
        Ok(Page::new(
            index,
            node.id,
            node.dict.clone(),
            resources,
            media_box,
            crop_box,
            rotation,
        ))
    }

    /// Iterates over all pages.
    pub fn pages(&self) -> impl Iterator<Item = Result<Page<'a>>> + '_ {
        let count = self.page_count().unwrap_or(0);
        (0..count).map(move |i| self.page(i))
    }

    /// Returns the decoded content stream(s) of a page, concatenated.
    ///
    /// Streams that fail to decode are skipped when the page has several
    /// content streams; an error is returned only if nothing could be decoded.
    pub fn page_content(&self, page: &Page<'a>) -> Result<Vec<u8>> {
        let Some(contents) = page.dict().get("Contents") else {
            return Ok(Vec::new());
        };
        let streams = match self.deref(contents)? {
            Object::Array(items) => items,
            other => vec![other],
        };
        let mut out = Vec::new();
        let mut first_error = None;
        let mut decoded_any = false;
        for item in &streams {
            let result = self.deref(item).and_then(|obj| match obj {
                Object::Stream(s) => Ok(self.decode_stream(&s)?.into_owned()),
                Object::Null => Ok(Vec::new()),
                other => Err(Error::TypeMismatch {
                    expected: "content stream",
                    found: other.type_name(),
                }),
            });
            match result {
                Ok(bytes) => {
                    decoded_any = true;
                    out.extend_from_slice(&bytes);
                    // Content streams may be split only between tokens.
                    out.push(b'\n');
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) if !decoded_any => Err(e),
            _ => Ok(out),
        }
    }
}
