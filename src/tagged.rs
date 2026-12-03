//! Widgets in the logical structure of tagged PDFs (ISO 32000-1 14.7),
//! shared by form editing and signing.
//!
//! A tagged widget is the object reference (`/OBJR`) of a `/Form` structure
//! element, found through the widget's `/StructParent` key in the parent
//! tree. New widgets (`form::add_fields`, new visible signature fields) get
//! a `/Form` element holding their object reference, at the end of the
//! document element, and their page the structure tab order (`/Tabs /S`,
//! PDF/UA 7.18.3). What flattening and removal change is in
//! `form/structure.rs`, on the same [`Structure`].

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::appearance::key;
use crate::document::Document;
use crate::object::{Dict, ObjId, Object};
use crate::write::{IncrementalUpdate, name};

/// Maximum depth of the parent tree (and, for removal, of empty elements
/// detached in a row).
pub(crate) const MAX_DEPTH: usize = 32;

/// The structure tree as the update changes it.
pub(crate) struct Structure<'a> {
    pub(crate) root_id: ObjId,
    pub(crate) root: Dict<'a>,
    pub(crate) root_changed: bool,
    /// The parent tree, read whole; written back as one flat node if it
    /// changes.
    pub(crate) tree: BTreeMap<i64, Object<'a>>,
    pub(crate) tree_changed: bool,
    /// Changed structure elements.
    pub(crate) elements: HashMap<ObjId, Dict<'a>>,
    /// Changed indirect parent-tree arrays (the MCIDs of a page).
    pub(crate) arrays: HashMap<ObjId, Vec<Object<'a>>>,
    /// The next MCID of each page, by its `/StructParents` key (used by
    /// flattening).
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) next_mcid: HashMap<i64, i64>,
    /// The next free parent-tree key.
    pub(crate) next_key: i64,
}

impl<'a> Structure<'a> {
    /// The document's structure tree, if it has one (an indirect
    /// `/StructTreeRoot`).
    pub(crate) fn load(doc: &Document<'a>) -> Option<Self> {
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

    /// A structure element as the update leaves it so far.
    pub(crate) fn element(&self, doc: &Document<'a>, id: ObjId) -> Option<Dict<'a>> {
        match self.elements.get(&id) {
            Some(element) => Some(element.clone()),
            None => doc.resolve_dict(&Object::Reference(id)).ok(),
        }
    }

    /// Records a new widget: a new `/Form` element holding its object
    /// reference, as the last kid of the document element (the root's only
    /// kid, else the root), and its parent-tree entry. Returns the widget's
    /// `/StructParent` key.
    pub(crate) fn added(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        page_id: ObjId,
        widget_id: ObjId,
    ) -> Option<i64> {
        let struct_key = self.next_key;
        let next_key = struct_key.checked_add(1)?;
        let parent = self.document_element(doc);
        let parent_dict = match parent {
            Some(id) => Some(self.element(doc, id)?),
            None => None,
        };
        let element_id = update.allocate();
        let mut objr = Dict::new();
        objr.insert(key("Type"), name("OBJR"));
        objr.insert(key("Obj"), Object::Reference(widget_id));
        objr.insert(key("Pg"), Object::Reference(page_id));
        let mut element = Dict::new();
        element.insert(key("Type"), name("StructElem"));
        element.insert(key("S"), name("Form"));
        element.insert(key("P"), Object::Reference(parent.unwrap_or(self.root_id)));
        element.insert(key("Pg"), Object::Reference(page_id));
        element.insert(key("K"), Object::Dictionary(objr));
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
        self.tree.insert(struct_key, Object::Reference(element_id));
        self.tree_changed = true;
        self.root
            .insert(key("ParentTreeNextKey"), Object::Integer(self.next_key));
        self.root_changed = true;
        Some(struct_key)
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
    pub(crate) fn write(mut self, update: &mut IncrementalUpdate<'_, 'a>) {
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
            node.insert(key("Nums"), Object::Array(nums));
            match self.root.get("ParentTree") {
                Some(Object::Reference(id)) => update.set(*id, Object::Dictionary(node)),
                _ => {
                    self.root.insert(key("ParentTree"), Object::Dictionary(node));
                    self.root_changed = true;
                }
            }
        }
        if self.root_changed {
            update.set(self.root_id, Object::Dictionary(self.root));
        }
    }
}

/// Gives a page of a tagged document the structure tab order (`/Tabs /S`)
/// unless it has a tab order; `true` if `page` changed.
pub(crate) fn set_structure_tab_order(page: &mut Dict<'_>) -> bool {
    if page.contains_key("Tabs") {
        return false;
    }
    page.insert(key("Tabs"), name("S"));
    true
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

/// Adds the kid `id` at the end of an element's (or the root's) `/K`.
fn append_kid<'a>(doc: &Document<'a>, element: &mut Dict<'a>, id: ObjId) {
    let mut items = match element.get("K").map(|k| (k.clone(), doc.deref(k))) {
        None => Vec::new(),
        Some((_, Ok(Object::Array(items)))) => items,
        Some((k, _)) => vec![k],
    };
    items.push(Object::Reference(id));
    match items.len() {
        1 => element.insert(key("K"), items.remove(0)),
        _ => element.insert(key("K"), Object::Array(items)),
    }
}
