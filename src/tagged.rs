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
//!
//! Changes are written in place: the parent tree and the ID tree keep their
//! nodes, and only the nodes whose entries or key ranges change are
//! rewritten. A direct `/StructTreeRoot` (inside the catalog) becomes an
//! indirect object when it changes, so that new elements can name it as
//! their parent (`/P` is an indirect reference, ISO 32000-1 Table 323).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::appearance::key;
use crate::document::Document;
use crate::object::{Dict, ObjId, Object, PdfString};
use crate::write::{IncrementalUpdate, name};

/// Maximum depth of the parent tree (and, for removal, of empty elements
/// detached in a row).
pub(crate) const MAX_DEPTH: usize = 32;

/// The structure tree as the update changes it.
pub(crate) struct Structure<'a> {
    /// The root's object: `None` while a direct root (inside the catalog)
    /// has not been given one.
    pub(crate) root_id: Option<ObjId>,
    /// Whether the root is direct inside the catalog.
    root_direct: bool,
    pub(crate) root: Dict<'a>,
    pub(crate) root_changed: bool,
    /// The parent tree's entries, read whole (for lookups); changes go
    /// through [`Structure::set_entry`] and [`Structure::remove_entry`].
    pub(crate) tree: BTreeMap<i64, Object<'a>>,
    /// Parent-tree keys whose entry changed (set or removed).
    changed_keys: BTreeSet<i64>,
    /// The first parent-tree key this update gives: keys from here on are
    /// new, after every key of the tree.
    first_new_key: i64,
    /// `/ID`s of the elements that left the tree: their `/IDTree` entries go.
    gone_ids: Vec<Vec<u8>>,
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
    /// The document's structure tree, if it has one. A direct
    /// `/StructTreeRoot` counts only when the catalog is an indirect object
    /// (the root is written back through it).
    pub(crate) fn load(doc: &Document<'a>) -> Option<Self> {
        let catalog = doc.catalog().ok()?;
        let (root_id, root) = match catalog.get("StructTreeRoot")? {
            Object::Reference(id) => (Some(*id), doc.resolve_dict(&Object::Reference(*id)).ok()?),
            Object::Dictionary(root) => {
                doc.trailer().get("Root")?.as_reference()?;
                (None, root.clone())
            }
            _ => return None,
        };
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
            root_direct: root_id.is_none(),
            root_id,
            root,
            root_changed: false,
            tree,
            changed_keys: BTreeSet::new(),
            first_new_key: next_key,
            gone_ids: Vec::new(),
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

    /// Sets the parent-tree entry `k`.
    pub(crate) fn set_entry(&mut self, k: i64, value: Object<'a>) {
        self.tree.insert(k, value);
        self.changed_keys.insert(k);
    }

    /// Removes the parent-tree entry `k`.
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) fn remove_entry(&mut self, k: i64) {
        self.tree.remove(&k);
        self.changed_keys.insert(k);
    }

    /// Records that `element` left the tree: its `/ID`, if it has one,
    /// leaves the ID tree.
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) fn element_gone(&mut self, doc: &Document<'a>, element: &Dict<'a>) {
        let id = element.get("ID").and_then(|i| doc.deref(i).ok());
        if let Some(id) = id.as_ref().and_then(Object::as_string) {
            self.gone_ids.push(id.to_vec());
        }
    }

    /// The root's object, given one now if the root is direct.
    fn root_ref(&mut self, update: &mut IncrementalUpdate<'_, 'a>) -> ObjId {
        *self.root_id.get_or_insert_with(|| update.allocate())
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
        let element = |parent_ref: ObjId| {
            let mut objr = Dict::new();
            objr.insert(key("Type"), name("OBJR"));
            objr.insert(key("Obj"), Object::Reference(widget_id));
            objr.insert(key("Pg"), Object::Reference(page_id));
            let mut element = Dict::new();
            element.insert(key("Type"), name("StructElem"));
            element.insert(key("S"), name("Form"));
            element.insert(key("P"), Object::Reference(parent_ref));
            element.insert(key("Pg"), Object::Reference(page_id));
            element.insert(key("K"), Object::Dictionary(objr));
            element
        };
        self.add_element(doc, update, element, Object::Reference)
    }

    /// Records a new page showing one figure: a new `/Figure` element with
    /// the alternative text `alt`, holding the page's marked content 0, as
    /// the last kid of the document element (the root's only kid, else the
    /// root), and the page's parent-tree entry (`[element]`). Returns the
    /// page's `/StructParents` key.
    #[cfg(feature = "append")]
    pub(crate) fn added_figure(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        page_id: ObjId,
        alt: &str,
    ) -> Option<i64> {
        let element = |parent_ref: ObjId| {
            let mut element = Dict::new();
            element.insert(key("Type"), name("StructElem"));
            element.insert(key("S"), name("Figure"));
            element.insert(key("P"), Object::Reference(parent_ref));
            element.insert(key("Pg"), Object::Reference(page_id));
            element.insert(key("K"), Object::Integer(0));
            element.insert(key("Alt"), crate::write::text_string(alt));
            element
        };
        self.add_element(doc, update, element, |id| Object::Array(vec![Object::Reference(id)]))
    }

    /// Adds a new structure element, built by `element` given its parent,
    /// as the last kid of the document element (or the root), with the
    /// parent-tree entry `entry(element)` at a new key, which it returns.
    fn add_element(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        element: impl FnOnce(ObjId) -> Dict<'a>,
        entry: impl FnOnce(ObjId) -> Object<'a>,
    ) -> Option<i64> {
        let struct_key = self.next_key;
        let next_key = struct_key.checked_add(1)?;
        let parent = self.document_element(doc);
        let parent_dict = match parent {
            Some(id) => Some(self.element(doc, id)?),
            None => None,
        };
        let parent_ref = match parent {
            Some(id) => id,
            None => self.root_ref(update),
        };
        let element_id = update.allocate();
        self.elements.insert(element_id, element(parent_ref));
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
        self.set_entry(struct_key, entry(element_id));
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
    /// and the ID tree (only their changed nodes), and the root.
    ///
    /// Call it after everything else in the update that rewrites the
    /// catalog: a direct root becomes an indirect object, and the catalog
    /// as the update leaves it is pointed to it.
    pub(crate) fn write(mut self, update: &mut IncrementalUpdate<'_, 'a>) {
        let doc = update.document();
        for (id, element) in std::mem::take(&mut self.elements) {
            update.set(id, Object::Dictionary(element));
        }
        for (id, items) in std::mem::take(&mut self.arrays) {
            update.set(id, Object::Array(items));
        }
        if !self.changed_keys.is_empty() {
            self.write_parent_tree(doc, update);
        }
        if !self.gone_ids.is_empty() {
            self.write_id_tree(doc, update);
        }
        if self.root_changed {
            let id = self.root_ref(update);
            update.set(id, Object::Dictionary(self.root));
            if self.root_direct {
                point_catalog(doc, update, id);
            }
        }
    }

    /// Writes the changed parent-tree entries: changed and removed keys in
    /// their leaves, new keys at the end of the last leaf.
    fn write_parent_tree(&mut self, doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>) {
        let changed = std::mem::take(&mut self.changed_keys);
        let (tree, first_new) = (&self.tree, self.first_new_key);
        let appended = changed
            .range(first_new..)
            .filter_map(|k| Some((*k, tree.get(k)?.clone())))
            .collect();
        let change = |k: &i64| (*k < first_new && changed.contains(k)).then(|| tree.get(k).cloned());
        let mut edit = TreeEdit {
            leaf: "Nums",
            key: Object::as_i64,
            to_object: |k| Object::Integer(*k),
            change: &change,
            appended,
        };
        match self.root.get("ParentTree").cloned() {
            Some(node) if doc.resolve_dict(&node).is_ok() => {
                if let Some(new) = edit_tree(doc, update, &node, &mut edit) {
                    self.root.insert(key("ParentTree"), new);
                    self.root_changed = true;
                }
            }
            // No (usable) parent tree: a new one, as one node.
            _ => {
                let nums = tree
                    .iter()
                    .flat_map(|(k, v)| [Object::Integer(*k), v.clone()])
                    .collect();
                let mut node = Dict::new();
                node.insert(key("Nums"), Object::Array(nums));
                self.root.insert(key("ParentTree"), Object::Dictionary(node));
                self.root_changed = true;
            }
        }
    }

    /// Removes the entries of the elements that left the tree from the ID
    /// tree.
    fn write_id_tree(&mut self, doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>) {
        let gone = std::mem::take(&mut self.gone_ids);
        let Some(node) = self.root.get("IDTree").cloned() else {
            return;
        };
        let change = |k: &Vec<u8>| gone.contains(k).then_some(None);
        let mut edit = TreeEdit {
            leaf: "Names",
            key: |o| o.as_string().map(<[u8]>::to_vec),
            to_object: |k| Object::String(PdfString::new(k.clone())),
            change: &change,
            appended: Vec::new(),
        };
        if let Some(new) = edit_tree(doc, update, &node, &mut edit) {
            self.root.insert(key("IDTree"), new);
            self.root_changed = true;
        }
    }
}

/// Points the catalog, as the update leaves it, to the root's new object.
fn point_catalog<'a>(doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>, root: ObjId) {
    let Some(catalog_id) = doc.trailer().get("Root").and_then(Object::as_reference) else {
        return;
    };
    let mut catalog = match update.pending(catalog_id) {
        Some(Object::Dictionary(catalog)) => catalog.clone(),
        _ => match doc.catalog() {
            Ok(catalog) => catalog.clone(),
            Err(_) => return,
        },
    };
    catalog.insert(key("StructTreeRoot"), Object::Reference(root));
    update.set(catalog_id, Object::Dictionary(catalog));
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

/// An edit of a number tree (`/Nums`) or a name tree (`/Names`), ISO
/// 32000-1 7.9.6 and 7.9.7.
struct TreeEdit<'e, 'a, K> {
    /// The entries of leaf nodes: `Nums` or `Names`.
    leaf: &'static str,
    /// Reads a key.
    key: fn(&Object<'a>) -> Option<K>,
    /// Writes a key (new entries, `/Limits`).
    to_object: fn(&K) -> Object<'a>,
    /// The new value of an entry: `None` keeps it, `Some(None)` removes it.
    change: &'e dyn Fn(&K) -> Option<Option<Object<'a>>>,
    /// New entries, in key order, after every key of the tree: they go at
    /// the end of its last leaf.
    appended: Vec<(K, Object<'a>)>,
}

/// What editing a node gives: its new dictionary if it changed, its key
/// range afterwards (`None`: no entries), and whether anything in it or
/// below it changed.
type Edited<'a, K> = (Option<Dict<'a>>, Option<(K, K)>, bool);

/// Edits a tree in place: only the nodes whose entries or key ranges change
/// are rewritten (an indirect node as its own object, a direct one inside
/// its parent); a node left without entries leaves its parent. Returns the
/// tree's new root when the root is a direct object that changed.
fn edit_tree<'a, K: Ord + Clone>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    tree: &Object<'a>,
    edit: &mut TreeEdit<'_, 'a, K>,
) -> Option<Object<'a>> {
    let root = doc.resolve_dict(tree).ok()?;
    let mut visited = HashSet::new();
    visited.extend(tree.as_reference());
    let (mut new_root, _, _) = edit_node(doc, update, &root, edit, true, 0, &mut visited);
    // Entries no leaf could take (the last one is unreadable, or was
    // reached twice): a new last leaf.
    if !edit.appended.is_empty() {
        let entries = std::mem::take(&mut edit.appended);
        let flat: Vec<Object<'a>> = entries
            .iter()
            .flat_map(|(k, v)| [(edit.to_object)(k), v.clone()])
            .collect();
        let mut dict = new_root.take().unwrap_or_else(|| root.clone());
        let kids_value = dict.get("Kids").cloned();
        match kids_value.as_ref().and_then(|k| current(doc, update, k)) {
            Some(Object::Array(mut kids)) => {
                let mut leaf = Dict::new();
                if let (Some((lo, _)), Some((hi, _))) = (entries.first(), entries.last()) {
                    leaf.insert(
                        key("Limits"),
                        Object::Array(vec![(edit.to_object)(lo), (edit.to_object)(hi)]),
                    );
                }
                leaf.insert(key(edit.leaf), Object::Array(flat));
                kids.push(Object::Reference(update.add(Object::Dictionary(leaf))));
                match kids_value {
                    Some(Object::Reference(id)) => {
                        update.set(id, Object::Array(kids));
                        // The root itself is unchanged, unless it already was.
                        if dict != root {
                            new_root = Some(dict);
                        }
                    }
                    _ => {
                        dict.insert(key("Kids"), Object::Array(kids));
                        new_root = Some(dict);
                    }
                }
            }
            _ => {
                dict.remove("Kids");
                dict.insert(key(edit.leaf), Object::Array(flat));
                new_root = Some(dict);
            }
        }
    }
    match (new_root, tree) {
        (Some(dict), Object::Reference(id)) => {
            update.set(*id, Object::Dictionary(dict));
            None
        }
        (Some(dict), _) => Some(Object::Dictionary(dict)),
        (None, _) => None,
    }
}

/// An object as the update leaves it so far (an indirect one resolved).
fn current<'a>(doc: &Document<'a>, update: &IncrementalUpdate<'_, 'a>, value: &Object<'a>) -> Option<Object<'a>> {
    match value {
        Object::Reference(id) => update.pending(*id).cloned().or_else(|| doc.resolve(*id).ok()),
        other => Some(other.clone()),
    }
}

/// Widens `range` to cover `lo..=hi`.
fn widen<K: Ord + Clone>(range: &mut Option<(K, K)>, lo: &K, hi: &K) {
    *range = Some(match range.take() {
        None => (lo.clone(), hi.clone()),
        Some((a, b)) => (a.min(lo.clone()), b.max(hi.clone())),
    });
}

/// A node's `/Limits`, if readable.
fn limits<'a, K>(doc: &Document<'a>, node: &Dict<'a>, read: fn(&Object<'a>) -> Option<K>) -> Option<(K, K)> {
    let Ok(Object::Array(limits)) = doc.deref(node.get("Limits")?) else {
        return None;
    };
    let [lo, hi] = &limits[..] else { return None };
    Some((read(&doc.deref(lo).ok()?)?, read(&doc.deref(hi).ok()?)?))
}

/// Edits one node of a tree and the nodes below it (see [`edit_tree`]);
/// `last` if it is on the tree's last path, where new entries go.
fn edit_node<'a, K: Ord + Clone>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    node: &Dict<'a>,
    edit: &mut TreeEdit<'_, 'a, K>,
    last: bool,
    depth: usize,
    visited: &mut HashSet<ObjId>,
) -> Edited<'a, K> {
    let mut dict = node.clone();
    let (mut changed, mut touched) = (false, false);
    let mut range = None;
    let kids_value = node.get("Kids").cloned();

    // The node's own entries; the last leaf also takes the new ones.
    let entries = node.get(edit.leaf).cloned();
    let takes_appended = last && kids_value.is_none() && !edit.appended.is_empty();
    let items = match entries.as_ref().map(|e| doc.deref(e)) {
        Some(Ok(Object::Array(items))) => Some(items),
        None if takes_appended => Some(Vec::new()),
        _ => None,
    };
    if let Some(items) = items {
        let mut out = Vec::with_capacity(items.len());
        let mut edited = false;
        let mut pairs = items.chunks_exact(2);
        for pair in &mut pairs {
            let (k_obj, value) = (&pair[0], &pair[1]);
            let Some(k) = doc.deref(k_obj).ok().and_then(|k| (edit.key)(&k)) else {
                out.extend([k_obj.clone(), value.clone()]);
                continue;
            };
            match (edit.change)(&k) {
                None => out.extend([k_obj.clone(), value.clone()]),
                Some(None) => {
                    edited = true;
                    continue;
                }
                Some(Some(new)) => {
                    out.extend([k_obj.clone(), new]);
                    edited = true;
                }
            }
            widen(&mut range, &k, &k);
        }
        out.extend(pairs.remainder().iter().cloned());
        if takes_appended {
            for (k, value) in std::mem::take(&mut edit.appended) {
                widen(&mut range, &k, &k);
                out.extend([(edit.to_object)(&k), value]);
            }
            edited = true;
        }
        if edited {
            touched = true;
            match entries {
                Some(Object::Reference(id)) => update.set(id, Object::Array(out)),
                _ => {
                    dict.insert(key(edit.leaf), Object::Array(out));
                    changed = true;
                }
            }
        }
    }

    // The kids.
    if let Some(kids_value) = kids_value {
        if let Ok(Object::Array(kids)) = doc.deref(&kids_value) {
            let count = kids.len();
            let mut out = Vec::with_capacity(count);
            let mut edited = false;
            for (i, kid) in kids.into_iter().enumerate() {
                let Ok(kid_dict) = doc.resolve_dict(&kid) else {
                    out.push(kid);
                    continue;
                };
                let fresh = kid.as_reference().is_none_or(|id| visited.insert(id));
                if !fresh || depth >= MAX_DEPTH {
                    if let Some((lo, hi)) = limits(doc, &kid_dict, edit.key) {
                        widen(&mut range, &lo, &hi);
                    }
                    out.push(kid);
                    continue;
                }
                let kid_last = last && i + 1 == count;
                let (new, kid_range, kid_touched) =
                    edit_node(doc, update, &kid_dict, edit, kid_last, depth + 1, visited);
                if let Some((lo, hi)) = &kid_range {
                    widen(&mut range, lo, hi);
                }
                if !kid_touched {
                    out.push(kid);
                    continue;
                }
                touched = true;
                if kid_range.is_none() {
                    // No entries left: the kid goes.
                    edited = true;
                    continue;
                }
                match (new, kid.as_reference()) {
                    (Some(new), Some(id)) => {
                        update.set(id, Object::Dictionary(new));
                        out.push(kid);
                    }
                    (Some(new), None) => {
                        out.push(Object::Dictionary(new));
                        edited = true;
                    }
                    (None, _) => out.push(kid),
                }
            }
            if edited {
                match kids_value {
                    Object::Reference(id) => update.set(id, Object::Array(out)),
                    _ => {
                        dict.insert(key("Kids"), Object::Array(out));
                        changed = true;
                    }
                }
            }
        }
    }

    // Every node but the root has /Limits: kept to its key range.
    if touched && node.contains_key("Limits") {
        match &range {
            Some((lo, hi)) => {
                if limits(doc, node, edit.key).as_ref() != Some(&(lo.clone(), hi.clone())) {
                    dict.insert(
                        key("Limits"),
                        Object::Array(vec![(edit.to_object)(lo), (edit.to_object)(hi)]),
                    );
                    changed = true;
                }
            }
            None => {
                dict.remove("Limits");
                changed = true;
            }
        }
    }
    (changed.then_some(dict), range, touched)
}
