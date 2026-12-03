//! The logical structure (tagged PDF, ISO 32000-1 14.7) of flattened and
//! removed widgets.
//!
//! A tagged widget is the object reference (`/OBJR`) of a `/Form` structure
//! element, found through the widget's `/StructParent` key in the parent
//! tree. Flattening turns that reference into marked content: the drawing
//! is wrapped in `/Form <</MCID n>> BDC … EMC`, the element points to the
//! marked content instead (`/K`), gets the `/PrintField` attributes of a
//! non-interactive form field (`/Role`, `/Checked`; ISO 32000-1 Table 340
//! and 14.8.5.6), and the page's parent-tree array maps the new MCID to
//! it. Removing a widget (or flattening one that draws nothing) drops the
//! reference, and an element left empty leaves its parent. Drawings of
//! widgets without a structure element are marked as artifacts. New widgets
//! (`form::add_fields`) get a `/Form` element holding their object
//! reference, at the end of the document element.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::fill::key;
use crate::content::operations;
use crate::document::Document;
use crate::object::{Dict, Name, ObjId, Object};
use crate::page::Page;
use crate::write::{IncrementalUpdate, name};

/// Maximum depth of the parent tree, and of empty elements detached in a
/// row.
const MAX_DEPTH: usize = 32;
/// Largest MCID given to a flattened widget (bounds the parent-tree array).
const MAX_MCID: i64 = 1 << 20;

/// What a flattened widget was, for its structure element's `/PrintField`
/// attributes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Role {
    /// `tv` (text value), `cb` (check box), `rb` (radio button) or `pb`
    /// (push button).
    pub(super) role: &'static str,
    /// For check boxes and radio buttons: whether the widget is on.
    pub(super) checked: Option<bool>,
}

/// How the drawing of a flattened widget is marked.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Marking {
    /// The document has no (usable) structure tree: not marked.
    Untagged,
    /// Tagged document, widget without a structure element.
    Artifact,
    /// The widget's structure element now holds this marked content.
    Tagged { tag: Vec<u8>, mcid: i64 },
}

impl Marking {
    /// The operators opening and closing the marked content.
    pub(super) fn operators(&self) -> (Vec<u8>, &'static str) {
        match self {
            Marking::Untagged => (Vec::new(), ""),
            Marking::Artifact => (b"/Artifact BMC\n".to_vec(), "EMC\n"),
            Marking::Tagged { tag, mcid } => {
                let mut open = Vec::new();
                crate::write::write_object(&mut open, &Object::Name(Name::new(tag.clone())));
                open.extend_from_slice(format!(" <</MCID {mcid}>> BDC\n").as_bytes());
                (open, "EMC\n")
            }
        }
    }
}

/// The structure tree as the update changes it.
pub(super) struct Structure<'a> {
    root_id: ObjId,
    root: Dict<'a>,
    root_changed: bool,
    /// The parent tree, read whole; written back as one flat node if it
    /// changes.
    tree: BTreeMap<i64, Object<'a>>,
    tree_changed: bool,
    /// Changed structure elements.
    elements: HashMap<ObjId, Dict<'a>>,
    /// Changed indirect parent-tree arrays (the MCIDs of a page).
    arrays: HashMap<ObjId, Vec<Object<'a>>>,
    /// The next MCID of each page, by its `/StructParents` key.
    next_mcid: HashMap<i64, i64>,
    /// The next free parent-tree key.
    next_key: i64,
}

impl<'a> Structure<'a> {
    /// The document's structure tree, if it has one (an indirect
    /// `/StructTreeRoot`).
    pub(super) fn load(doc: &Document<'a>) -> Option<Self> {
        let catalog = doc.catalog().ok()?;
        let root_id = catalog.get("StructTreeRoot")?.as_reference()?;
        let root = doc.resolve_dict(&Object::Reference(root_id)).ok()?;
        let mut tree = BTreeMap::new();
        if let Some(node) = root.get("ParentTree") {
            read_tree(doc, node, &mut tree, 0, &mut HashSet::new());
        }
        let declared = root
            .get("ParentTreeNextKey")
            .and_then(|k| doc.deref(k).ok()?.as_i64())
            .unwrap_or(0);
        let next_key = tree.keys().next_back().map_or(0, |k| k.saturating_add(1)).max(declared);
        Some(Structure {
            root_id,
            root,
            root_changed: false,
            tree,
            tree_changed: false,
            elements: HashMap::new(),
            arrays: HashMap::new(),
            next_mcid: HashMap::new(),
            next_key,
        })
    }

    /// The widget's parent-tree key and structure element, if it has one.
    fn element_of(&self, doc: &Document<'a>, widget: &Dict<'a>) -> Option<(i64, ObjId)> {
        let key = widget.get("StructParent").and_then(|k| doc.deref(k).ok()?.as_i64())?;
        let element = self.tree.get(&key)?.as_reference()?;
        Some((key, element))
    }

    /// A structure element as the update leaves it so far.
    fn element(&self, doc: &Document<'a>, id: ObjId) -> Option<Dict<'a>> {
        match self.elements.get(&id) {
            Some(element) => Some(element.clone()),
            None => doc.resolve_dict(&Object::Reference(id)).ok(),
        }
    }

    /// Records that the widget is drawn into `page` (whose dictionary, as
    /// the update writes it, is `page_dict`), and returns how to mark the
    /// drawing.
    pub(super) fn flattened(
        &mut self,
        doc: &Document<'a>,
        page: &Page<'a>,
        page_dict: &mut Dict<'a>,
        widget_id: ObjId,
        widget: &Dict<'a>,
        role: Option<Role>,
    ) -> Marking {
        let Some((key, element_id)) = self.element_of(doc, widget) else {
            return Marking::Artifact;
        };
        let (Some(mut element), Some(page_id)) = (self.element(doc, element_id), page.id()) else {
            return Marking::Artifact;
        };
        let Some(page_key) = self.page_key(doc, page_dict) else {
            return Marking::Artifact;
        };
        let mcid = self.mcid(doc, page, page_key);
        if !self.map_mcid(doc, page_key, mcid, element_id) {
            return Marking::Artifact;
        }
        // The widget's own parent-tree entry goes with it.
        self.tree.remove(&key);
        self.tree_changed = true;
        // The element's /K: the marked content instead of the widget.
        let content = match element.get("Pg").and_then(Object::as_reference) == Some(page_id) {
            true => Object::Integer(mcid),
            false => {
                let mut mcr = Dict::new();
                mcr.insert(key_name("Type"), name("MCR"));
                mcr.insert(key_name("Pg"), Object::Reference(page_id));
                mcr.insert(key_name("MCID"), Object::Integer(mcid));
                Object::Dictionary(mcr)
            }
        };
        replace_reference(doc, &mut element, widget_id, Some(content));
        if let Some(role) = role {
            add_print_field(doc, &mut element, role);
        }
        let tag = element.get_name("S").unwrap_or(b"Form").to_vec();
        self.elements.insert(element_id, element);
        Marking::Tagged { tag, mcid }
    }

    /// Records that the widget is gone without a drawing: its reference
    /// leaves its structure element, and an element left empty leaves its
    /// parent.
    pub(super) fn removed(&mut self, doc: &Document<'a>, widget_id: ObjId, widget: &Dict<'a>) {
        let Some((key, element_id)) = self.element_of(doc, widget) else {
            return;
        };
        self.tree.remove(&key);
        self.tree_changed = true;
        let Some(mut element) = self.element(doc, element_id) else {
            return;
        };
        replace_reference(doc, &mut element, widget_id, None);
        let empty = is_empty(doc, &element);
        self.elements.insert(element_id, element);
        if empty {
            self.detach(doc, element_id, 0);
        }
    }

    /// Takes the empty element `id` out of its parent's `/K`; a parent left
    /// empty goes too (not the root).
    fn detach(&mut self, doc: &Document<'a>, id: ObjId, depth: usize) {
        let Some(element) = self.element(doc, id) else { return };
        let Some(parent_id) = element.get("P").and_then(Object::as_reference) else {
            return;
        };
        if parent_id == self.root_id {
            remove_kid(doc, &mut self.root, id);
            self.root_changed = true;
            return;
        }
        let Some(mut parent) = self.element(doc, parent_id) else {
            return;
        };
        remove_kid(doc, &mut parent, id);
        let empty = is_empty(doc, &parent);
        self.elements.insert(parent_id, parent);
        if empty && depth < MAX_DEPTH {
            self.detach(doc, parent_id, depth + 1);
        }
    }

    /// The page's `/StructParents` key; a page without one gets the next
    /// free key (set in `page_dict`, with an empty parent-tree array).
    fn page_key(&mut self, doc: &Document<'a>, page_dict: &mut Dict<'a>) -> Option<i64> {
        if let Some(key) = page_dict.get("StructParents") {
            return doc.deref(key).ok()?.as_i64();
        }
        let key = self.next_key;
        self.next_key = key.checked_add(1)?;
        page_dict.insert(key_name("StructParents"), Object::Integer(key));
        self.tree.insert(key, Object::Array(Vec::new()));
        self.tree_changed = true;
        self.root
            .insert(key_name("ParentTreeNextKey"), Object::Integer(self.next_key));
        self.root_changed = true;
        Some(key)
    }

    /// The next MCID of the page: past the page's parent-tree array and
    /// every MCID in its content.
    fn mcid(&mut self, doc: &Document<'a>, page: &Page<'a>, page_key: i64) -> i64 {
        let next = match self.next_mcid.get(&page_key) {
            Some(&next) => next,
            None => {
                let mapped = match self.tree.get(&page_key).map(|v| doc.deref(v)) {
                    Some(Ok(Object::Array(items))) => items.len() as i64,
                    _ => 0,
                };
                let content = doc.page_content(page).unwrap_or_default();
                let used = operations(&content)
                    .filter(|op| op.operator == b"BDC")
                    .filter_map(|op| match op.operands.get(1) {
                        Some(Object::Dictionary(d)) => d.get("MCID")?.as_i64(),
                        _ => None,
                    })
                    .max()
                    .map_or(0, |m| m.saturating_add(1));
                mapped.max(used)
            }
        };
        self.next_mcid.insert(page_key, next.saturating_add(1));
        next
    }

    /// Maps `mcid` of the page to `element` in the parent tree; `false` if
    /// the page's entry is unusable or the MCID too large.
    fn map_mcid(&mut self, doc: &Document<'a>, page_key: i64, mcid: i64, element: ObjId) -> bool {
        let Ok(index) = usize::try_from(mcid) else { return false };
        if mcid > MAX_MCID {
            return false;
        }
        let place = |items: &mut Vec<Object<'a>>| {
            if items.len() <= index {
                items.resize(index + 1, Object::Null);
            }
            items[index] = Object::Reference(element);
        };
        match self.tree.get(&page_key).cloned() {
            Some(Object::Reference(array)) => {
                let mut items = match self.arrays.get(&array) {
                    Some(items) => items.clone(),
                    None => match doc.resolve(array) {
                        Ok(Object::Array(items)) => items,
                        _ => return false,
                    },
                };
                place(&mut items);
                self.arrays.insert(array, items);
            }
            Some(Object::Array(mut items)) => {
                place(&mut items);
                self.tree.insert(page_key, Object::Array(items));
                self.tree_changed = true;
            }
            _ => return false,
        }
        true
    }

    /// Records a new widget: a new `/Form` element holding its object
    /// reference, as the last kid of the document element (the root's only
    /// kid, else the root), and its parent-tree entry. Returns the widget's
    /// `/StructParent` key.
    pub(super) fn added(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        page_id: ObjId,
        widget_id: ObjId,
    ) -> Option<i64> {
        let key = self.next_key;
        let next_key = key.checked_add(1)?;
        let parent = self.document_element(doc);
        let parent_dict = match parent {
            Some(id) => Some(self.element(doc, id)?),
            None => None,
        };
        let element_id = update.allocate();
        let mut objr = Dict::new();
        objr.insert(key_name("Type"), name("OBJR"));
        objr.insert(key_name("Obj"), Object::Reference(widget_id));
        objr.insert(key_name("Pg"), Object::Reference(page_id));
        let mut element = Dict::new();
        element.insert(key_name("Type"), name("StructElem"));
        element.insert(key_name("S"), name("Form"));
        element.insert(key_name("P"), Object::Reference(parent.unwrap_or(self.root_id)));
        element.insert(key_name("Pg"), Object::Reference(page_id));
        element.insert(key_name("K"), Object::Dictionary(objr));
        self.elements.insert(element_id, element);
        match (parent, parent_dict) {
            (Some(parent_id), Some(mut parent)) => {
                append_kid(doc, &mut parent, element_id);
                self.elements.insert(parent_id, parent);
            }
            _ => {
                append_kid(doc, &mut self.root, element_id);
                self.root_changed = true;
            }
        }
        self.next_key = next_key;
        self.tree.insert(key, Object::Reference(element_id));
        self.tree_changed = true;
        self.root
            .insert(key_name("ParentTreeNextKey"), Object::Integer(self.next_key));
        self.root_changed = true;
        Some(key)
    }

    /// The root's only kid when it is a structure element (normally
    /// `/Document`), as new elements' parent.
    fn document_element(&self, doc: &Document<'a>) -> Option<ObjId> {
        let only = match self.root.get("K").map(|k| (k.clone(), doc.deref(k))) {
            Some((_, Ok(Object::Array(items)))) if items.len() == 1 => items.into_iter().next()?,
            Some((Object::Reference(id), Ok(Object::Dictionary(_)))) => Object::Reference(id),
            _ => return None,
        };
        let id = only.as_reference()?;
        let element = self.element(doc, id)?;
        element.get_name("S").is_some().then_some(id)
    }

    /// Writes what changed: elements, parent-tree arrays, the parent tree
    /// (as one flat `/Nums` node in place of its root) and the root.
    pub(super) fn write(mut self, update: &mut IncrementalUpdate<'_, 'a>) {
        for (id, element) in self.elements {
            update.set(id, Object::Dictionary(element));
        }
        for (id, items) in self.arrays {
            update.set(id, Object::Array(items));
        }
        if self.tree_changed {
            let nums = self
                .tree
                .into_iter()
                .flat_map(|(k, v)| [Object::Integer(k), v])
                .collect();
            let mut node = Dict::new();
            node.insert(key_name("Nums"), Object::Array(nums));
            match self.root.get("ParentTree") {
                Some(Object::Reference(id)) => update.set(*id, Object::Dictionary(node)),
                _ => {
                    self.root.insert(key_name("ParentTree"), Object::Dictionary(node));
                    self.root_changed = true;
                }
            }
        }
        if self.root_changed {
            update.set(self.root_id, Object::Dictionary(self.root));
        }
    }
}

fn key_name(k: &str) -> Name<'static> {
    key(k)
}

/// Reads a number tree (`/Nums` leaves under `/Kids`) into `out`.
fn read_tree<'a>(
    doc: &Document<'a>,
    node: &Object<'a>,
    out: &mut BTreeMap<i64, Object<'a>>,
    depth: usize,
    visited: &mut HashSet<ObjId>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    if let Some(id) = node.as_reference() {
        if !visited.insert(id) {
            return;
        }
    }
    let Ok(dict) = doc.resolve_dict(node) else { return };
    if let Some(Ok(Object::Array(nums))) = dict.get("Nums").map(|n| doc.deref(n)) {
        for pair in nums.chunks_exact(2) {
            if let Some(k) = doc.deref(&pair[0]).ok().and_then(|k| k.as_i64()) {
                out.entry(k).or_insert_with(|| pair[1].clone());
            }
        }
    }
    if let Some(Ok(Object::Array(kids))) = dict.get("Kids").map(|k| doc.deref(k)) {
        for kid in &kids {
            read_tree(doc, kid, out, depth + 1, visited);
        }
    }
}

/// Whether `/K` item `item` is an object reference to `widget`.
fn refers_to<'a>(doc: &Document<'a>, item: &Object<'a>, widget: ObjId) -> bool {
    doc.resolve_dict(item)
        .is_ok_and(|d| d.get("Obj").and_then(Object::as_reference) == Some(widget))
}

/// Replaces the object references to `widget` in the element's `/K` with
/// `with` (or removes them); without one, `with` is added.
fn replace_reference<'a>(doc: &Document<'a>, element: &mut Dict<'a>, widget: ObjId, with: Option<Object<'a>>) {
    let items = match element.get("K").map(|k| (k.clone(), doc.deref(k))) {
        None => Vec::new(),
        Some((_, Ok(Object::Array(items)))) => items,
        Some((k, _)) => vec![k],
    };
    let mut kept = Vec::with_capacity(items.len() + 1);
    let mut replaced = false;
    for item in items {
        if refers_to(doc, &item, widget) {
            if let (false, Some(with)) = (replaced, &with) {
                kept.push(with.clone());
            }
            replaced = true;
        } else {
            kept.push(item);
        }
    }
    if let (false, Some(with)) = (replaced, with) {
        kept.push(with);
    }
    match kept.len() {
        0 => {
            element.remove("K");
        }
        1 => element.insert(key_name("K"), kept.remove(0)),
        _ => element.insert(key_name("K"), Object::Array(kept)),
    }
}

/// Removes the kid `id` from an element's (or the root's) `/K`.
fn remove_kid<'a>(doc: &Document<'a>, element: &mut Dict<'a>, id: ObjId) {
    let items = match element.get("K").map(|k| (k.clone(), doc.deref(k))) {
        None => return,
        Some((_, Ok(Object::Array(items)))) => items,
        Some((k, _)) => vec![k],
    };
    let kept: Vec<Object<'a>> = items.into_iter().filter(|k| k.as_reference() != Some(id)).collect();
    match kept.len() {
        0 => {
            element.remove("K");
        }
        1 => element.insert(key_name("K"), kept.into_iter().next().unwrap_or(Object::Null)),
        _ => element.insert(key_name("K"), Object::Array(kept)),
    }
}

/// Adds the kid `id` at the end of an element's (or the root's) `/K`.
fn append_kid<'a>(doc: &Document<'a>, element: &mut Dict<'a>, id: ObjId) {
    let mut items = match element.get("K").map(|k| (k.clone(), doc.deref(k))) {
        None => Vec::new(),
        Some((_, Ok(Object::Array(items)))) => items,
        Some((k, _)) => vec![k],
    };
    items.push(Object::Reference(id));
    match items.len() {
        1 => element.insert(key_name("K"), items.remove(0)),
        _ => element.insert(key_name("K"), Object::Array(items)),
    }
}

/// Whether an element has no kids left.
fn is_empty<'a>(doc: &Document<'a>, element: &Dict<'a>) -> bool {
    match element.get("K").map(|k| doc.deref(k)) {
        None => true,
        Some(Ok(Object::Array(items))) => items.is_empty(),
        Some(_) => false,
    }
}

/// Adds the `/PrintField` attributes (unless the element has some).
fn add_print_field<'a>(doc: &Document<'a>, element: &mut Dict<'a>, role: Role) {
    let mut attributes = Dict::new();
    attributes.insert(key_name("O"), name("PrintField"));
    attributes.insert(key_name("Role"), name(role.role));
    if let Some(on) = role.checked {
        attributes.insert(key_name("Checked"), name(if on { "on" } else { "off" }));
    }
    let mut items = match element.get("A").map(|a| (a.clone(), doc.deref(a))) {
        None => Vec::new(),
        Some((_, Ok(Object::Array(items)))) => items,
        Some((a, _)) => vec![a],
    };
    let has_print_field = items.iter().any(|a| {
        doc.resolve_dict(a)
            .is_ok_and(|d| d.get_name("O") == Some(&b"PrintField"[..]))
    });
    if has_print_field {
        return;
    }
    items.push(Object::Dictionary(attributes));
    match items.len() {
        1 => element.insert(key_name("A"), items.remove(0)),
        _ => element.insert(key_name("A"), Object::Array(items)),
    }
}
