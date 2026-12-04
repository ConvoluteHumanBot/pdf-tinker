//! Deep copy of the objects an imported page needs, from its source
//! document into the update, with new object numbers.
//!
//! Each object reachable from what is copied is copied once (a font used by
//! every imported page is copied once), lazily: a reference allocates the
//! new number and queues the object, [`Copier::drain`] copies the queue.
//! Streams are copied as stored (no decoding).
//!
//! The copy never follows references into what belongs to the source
//! document as a whole: its catalog, page tree and pages that are not
//! imported, logical structure, articles, document parts, signatures, and
//! annotations or form fields that are not imported. Such references become
//! `null`. Structure links (`/StructParent`, `/StructParents`) are dropped,
//! and `/Parent` is kept only in annotations and form fields (elsewhere it
//! leads into the source's page tree or outline).

use std::collections::{HashMap, HashSet};

use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, ObjId, Object, Stream};
use crate::write::{IncrementalUpdate, name, text_string};

/// Maximum number of objects one append copies from its sources.
pub(super) const MAX_COPIED_OBJECTS: usize = 2_000_000;
/// Maximum number of name-tree nodes read to find a named destination.
const MAX_NAME_TREE_NODES: usize = 10_000;
/// Maximum depth of a name tree.
const MAX_NAME_TREE_DEPTH: usize = 32;

/// Dictionary types that belong to the source document as a whole.
const DOCUMENT_TYPES: [&[u8]; 15] = [
    b"Catalog",
    b"Pages",
    b"Page",
    b"StructTreeRoot",
    b"StructElem",
    b"MCR",
    b"OBJR",
    b"Thread",
    b"Bead",
    b"DPart",
    b"DPartRoot",
    b"Sig",
    b"DocTimeStamp",
    b"Outlines",
    b"ObjStm",
];

/// What changes in a top-level form field copied into the target.
#[derive(Default)]
pub(super) struct TopField {
    /// A new partial name (`/T`), when the target has a field of that name.
    pub(super) rename: Option<String>,
    /// Entries it inherited from the source's AcroForm (`/DA`, `/Q`), set
    /// on it unless it has its own.
    pub(super) defaults: Vec<(&'static str, Object<'static>)>,
}

/// Copies objects of one source document.
pub(super) struct Copier<'s, 'b> {
    pub(super) doc: &'s Document<'b>,
    /// Source object -> new object.
    memo: HashMap<ObjId, ObjId>,
    /// Source objects that are never copied (become `null`).
    refused: HashSet<ObjId>,
    /// Allocated but not copied yet: (new, source, object).
    queue: Vec<(ObjId, ObjId, Object<'b>)>,
    /// Imported pages: source page -> new page.
    pub(super) pages: HashMap<ObjId, ObjId>,
    /// Imported annotations: source annotation -> its new page.
    pub(super) annotations: HashMap<ObjId, ObjId>,
    /// Imported form fields and widgets (the nodes of the field tree that
    /// lead to an imported widget).
    pub(super) fields: HashSet<ObjId>,
    /// Imported top-level fields.
    pub(super) tops: HashMap<ObjId, TopField>,
    /// Widgets of signed signature fields: copied without the signature
    /// value and appearance.
    pub(super) signed_widgets: HashSet<ObjId>,
    /// Streams drawn as form XObjects (they get `/Subtype /Form` if they
    /// lack it).
    pub(super) forms: HashSet<ObjId>,
    /// Optional content groups copied: (source, new).
    pub(super) layers: Vec<(ObjId, ObjId)>,
    catalog: Option<Dict<'b>>,
    /// Objects this append may still copy.
    pub(super) budget: usize,
    exhausted: bool,
}

impl<'s, 'b> Copier<'s, 'b> {
    pub(super) fn new(doc: &'s Document<'b>, budget: usize) -> Self {
        Copier {
            doc,
            memo: HashMap::new(),
            refused: HashSet::new(),
            queue: Vec::new(),
            pages: HashMap::new(),
            annotations: HashMap::new(),
            fields: HashSet::new(),
            tops: HashMap::new(),
            signed_widgets: HashSet::new(),
            forms: HashSet::new(),
            layers: Vec::new(),
            catalog: doc.catalog().ok(),
            budget,
            exhausted: false,
        }
    }

    /// The new object of a source object copied so far.
    pub(super) fn copied(&self, id: ObjId) -> Option<ObjId> {
        self.memo.get(&id).copied()
    }

    /// The copy of a reference: the new page of an imported page, the new
    /// object of a copied one (allocated and queued on first use), or
    /// `null` for objects that are not copied.
    pub(super) fn reference(&mut self, update: &mut IncrementalUpdate<'_, '_>, id: ObjId) -> Object<'static> {
        if let Some(&page) = self.pages.get(&id) {
            return Object::Reference(page);
        }
        if let Some(&new) = self.memo.get(&id) {
            return Object::Reference(new);
        }
        if self.refused.contains(&id) {
            return Object::Null;
        }
        let obj = match self.doc.resolve(id) {
            Ok(Object::Null) | Err(_) => return Object::Null,
            Ok(obj) => obj,
        };
        if self.excluded(id, &obj) {
            self.refused.insert(id);
            return Object::Null;
        }
        if self.budget == 0 {
            self.exhausted = true;
            return Object::Null;
        }
        self.budget -= 1;
        let new = update.allocate();
        self.memo.insert(id, new);
        self.queue.push((new, id, obj));
        Object::Reference(new)
    }

    /// Whether a source object is one the copy never follows.
    fn excluded(&self, id: ObjId, obj: &Object<'b>) -> bool {
        let Some(dict) = obj.as_dict() else {
            return false;
        };
        if self.annotations.contains_key(&id) || self.fields.contains(&id) {
            return false;
        }
        if dict.type_name().is_some_and(|t| DOCUMENT_TYPES.contains(&t)) || dict.contains_key("ByteRange") {
            return true;
        }
        // Annotations and form fields that are not imported.
        let annotation =
            dict.type_name() == Some(&b"Annot"[..]) || (dict.contains_key("Subtype") && dict.contains_key("Rect"));
        let field = dict.contains_key("FT") || (dict.contains_key("T") && dict.contains_key("Kids"));
        annotation || field
    }

    /// Copies a direct value (references are copied with
    /// [`Copier::reference`]).
    pub(super) fn value(&mut self, update: &mut IncrementalUpdate<'_, '_>, v: &Object<'b>) -> Object<'static> {
        match v {
            Object::Reference(id) => self.reference(update, *id),
            Object::Array(items) => Object::Array(items.iter().map(|i| self.value(update, i)).collect()),
            Object::Dictionary(d) => self
                .dict(update, None, d, None, false)
                .map_or(Object::Null, Object::Dictionary),
            // Streams are always indirect objects.
            Object::Stream(_) => Object::Null,
            other => other.clone().into_owned(),
        }
    }

    /// Copies a dictionary: `src` is its object when indirect, `annotation`
    /// the new page of an imported annotation given directly (indirect ones
    /// are found through `src`). `None` for a go-to action whose destination
    /// is not imported (the action is dropped).
    pub(super) fn dict(
        &mut self,
        update: &mut IncrementalUpdate<'_, '_>,
        src: Option<ObjId>,
        d: &Dict<'b>,
        annotation: Option<ObjId>,
        stream: bool,
    ) -> Option<Dict<'static>> {
        let annotation = annotation.or_else(|| src.and_then(|id| self.annotations.get(&id).copied()));
        let field = src.is_some_and(|id| self.fields.contains(&id));
        let signed = src.is_some_and(|id| self.signed_widgets.contains(&id));
        let go_to = d.get_name("S") == Some(&b"GoTo"[..]);
        let mut out = Dict::new();
        for (k, v) in d.iter() {
            let value = match k.as_bytes() {
                b"StructParent" | b"StructParents" => continue,
                b"Length" if stream => continue,
                b"Parent" if annotation.is_none() && !field => continue,
                // Set below: the new page.
                b"P" if annotation.is_some() => continue,
                b"Dest" if annotation.is_some() => match self.destination(v) {
                    Some(dest) => dest,
                    None => continue,
                },
                b"D" if go_to => self.destination(v)?,
                b"SD" if go_to => continue,
                b"Kids" if field => self.kids(update, v),
                b"V" if field && self.is_signature(v) => continue,
                b"AP" | b"AS" if signed => continue,
                b"T" if field => match src.and_then(|id| self.tops.get(&id)).and_then(|t| t.rename.clone()) {
                    Some(new) => text_string(&new),
                    None => self.value(update, v),
                },
                _ => self.value(update, v),
            };
            out.insert(k.clone().into_owned(), value);
        }
        if let Some(page) = annotation {
            out.insert(Name::new(&b"P"[..]), Object::Reference(page));
        }
        if let Some(top) = src.and_then(|id| self.tops.get(&id)) {
            for (k, v) in &top.defaults {
                if !out.contains_key(k) {
                    out.insert(Name::new(k.as_bytes()), v.clone());
                }
            }
        }
        Some(out)
    }

    /// The `/Kids` of an imported field: only the kids that lead to an
    /// imported widget.
    fn kids(&mut self, update: &mut IncrementalUpdate<'_, '_>, v: &Object<'b>) -> Object<'static> {
        let Ok(Object::Array(kids)) = self.doc.deref(v) else {
            return Object::Array(Vec::new());
        };
        let ids: Vec<ObjId> = kids
            .iter()
            .filter_map(Object::as_reference)
            .filter(|id| self.fields.contains(id))
            .collect();
        Object::Array(ids.into_iter().map(|id| self.reference(update, id)).collect())
    }

    /// Whether a field value is a signature dictionary.
    fn is_signature(&self, v: &Object<'b>) -> bool {
        self.doc
            .resolve_dict(v)
            .is_ok_and(|d| matches!(d.type_name(), Some(b"Sig" | b"DocTimeStamp")) || d.contains_key("ByteRange"))
    }

    /// A destination (explicit, or named and looked up in the source's
    /// `/Dests` or `/Names /Dests`) as an explicit destination to the
    /// imported page; `None` when its page is not imported.
    pub(super) fn destination(&self, v: &Object<'b>) -> Option<Object<'static>> {
        let doc = self.doc;
        let mut value = doc.deref(v).ok()?;
        value = match value {
            Object::Name(n) => {
                let dests = doc.resolve_dict(self.catalog.as_ref()?.get("Dests")?).ok()?;
                doc.deref(dests.get_bytes(n.as_bytes())?).ok()?
            }
            Object::String(s) => {
                let names = doc.resolve_dict(self.catalog.as_ref()?.get("Names")?).ok()?;
                let found = name_tree_lookup(doc, names.get("Dests")?, s.as_bytes())?;
                doc.deref(&found).ok()?
            }
            other => other,
        };
        if let Object::Dictionary(d) = &value {
            value = doc.deref(d.get("D")?).ok()?;
        }
        let Object::Array(items) = value else {
            return None;
        };
        let page = *self.pages.get(&items.first()?.as_reference()?)?;
        let mut out = vec![Object::Reference(page)];
        for item in &items[1..] {
            out.push(match doc.deref(item) {
                Ok(o @ (Object::Integer(_) | Object::Real(_) | Object::Name(_) | Object::Null)) => o.into_owned(),
                _ => Object::Null,
            });
        }
        Some(Object::Array(out))
    }

    /// Copies everything queued, and what that refers to.
    pub(super) fn drain(&mut self, update: &mut IncrementalUpdate<'_, '_>) -> Result<()> {
        while let Some((new, src, obj)) = self.queue.pop() {
            let copied = match obj {
                Object::Dictionary(d) => {
                    if d.type_name() == Some(&b"OCG"[..]) {
                        self.layers.push((src, new));
                    }
                    self.dict(update, Some(src), &d, None, false)
                        .map_or(Object::Null, Object::Dictionary)
                }
                Object::Stream(s) => {
                    let mut dict = self.dict(update, Some(src), &s.dict, None, true).unwrap_or_default();
                    if self.forms.contains(&src) && !dict.contains_key("Subtype") {
                        dict.insert(Name::new(&b"Subtype"[..]), name("Form"));
                    }
                    Object::Stream(Stream::new(dict, s.data.into_owned()))
                }
                other => self.value(update, &other),
            };
            update.set(new, copied);
        }
        if self.exhausted {
            return Err(Error::LimitExceeded("objects copied from the appended documents"));
        }
        Ok(())
    }
}

/// The value of `key` in a name tree (ISO 32000-1 7.9.6), reading only the
/// nodes whose `/Limits` may hold it.
fn name_tree_lookup<'b>(doc: &Document<'b>, root: &Object<'b>, key: &[u8]) -> Option<Object<'b>> {
    let mut stack = vec![(root.clone(), 0usize)];
    let mut visited = 0usize;
    while let Some((node, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_NAME_TREE_NODES {
            return None;
        }
        let Ok(dict) = doc.resolve_dict(&node) else { continue };
        if depth > 0 {
            if let Some(Ok(Object::Array(limits))) = dict.get("Limits").map(|l| doc.deref(l)) {
                let bound = |i: usize| limits.get(i).and_then(|l| doc.deref(l).ok());
                let (lo, hi) = (bound(0), bound(1));
                let below = lo.as_ref().and_then(|l| l.as_string()).is_some_and(|l| key < l);
                let above = hi.as_ref().and_then(|h| h.as_string()).is_some_and(|h| key > h);
                if below || above {
                    continue;
                }
            }
        }
        if let Some(Ok(Object::Array(names))) = dict.get("Names").map(|n| doc.deref(n)) {
            for pair in names.chunks_exact(2) {
                if doc.deref(&pair[0]).ok().as_ref().and_then(Object::as_string) == Some(key) {
                    return Some(pair[1].clone());
                }
            }
        }
        if depth < MAX_NAME_TREE_DEPTH {
            if let Some(Ok(Object::Array(kids))) = dict.get("Kids").map(|k| doc.deref(k)) {
                stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
            }
        }
    }
    None
}
