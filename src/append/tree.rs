//! The page tree changes of an append: the new pages hang from the root
//! `/Pages` node (directly, or below one new intermediate node), whose
//! `/Kids` and `/Count` grow. Only the root node is read and rewritten (or
//! its `/Kids` array and `/Count` object, when they are indirect); the rest
//! of the tree is untouched.

use super::catalog::CatalogEdit;
use super::{key, numbers, page_dict};
use crate::document::{Document, MAX_PAGES};
use crate::error::{Error, Result};
use crate::object::{Dict, ObjId, Object};
use crate::write::{IncrementalUpdate, name};

/// With more new pages than this, they go below one new `/Pages` node
/// instead of directly below the root, so that the root (rewritten by every
/// append) stays small.
pub(super) const INTERMEDIATE_NODE_THRESHOLD: usize = 16;

/// The root of the page tree, as the update changes it.
pub(super) struct PageTree<'a> {
    /// The root node's object (new when the catalog held it directly).
    root: ObjId,
    root_dict: Dict<'a>,
    /// Whether the root dictionary must be written (its `/Kids` or `/Count`
    /// are direct, or it is new).
    root_changed: bool,
    kids: Vec<Object<'a>>,
    /// The `/Kids` array's object, when it is indirect.
    kids_id: Option<ObjId>,
    /// The number of pages before the update.
    count: usize,
    /// The `/Count` integer's object, when it is indirect.
    count_id: Option<ObjId>,
    /// The parent of the new pages: the root or a new intermediate node.
    parent: ObjId,
    /// The root sets a `/CropBox` that new pages must not inherit.
    crop_box: bool,
    /// The root sets a `/Rotate` that new pages must not inherit.
    rotate: bool,
}

impl<'a> PageTree<'a> {
    /// Reads the root of the page tree, for an update adding `added` pages.
    /// A root held directly by the catalog (the specification wants an
    /// indirect object) becomes an indirect object, and the catalog is
    /// rewritten to refer to it.
    pub(super) fn load(
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        catalog: &mut CatalogEdit<'a>,
        added: usize,
    ) -> Result<Self> {
        let pages = catalog.dict.get("Pages").ok_or(Error::MissingKey("Pages"))?.clone();
        let root_dict = doc.resolve_dict(&pages)?;
        let is_pages_node = match root_dict.type_name() {
            Some(b"Page") => false,
            Some(b"Pages") => true,
            _ => root_dict.contains_key("Kids"),
        };
        if !is_pages_node {
            return Err(Error::InvalidInput("the root of the page tree is not a /Pages node"));
        }
        let (root, root_changed) = match pages.as_reference() {
            Some(id) => (id, false),
            None => {
                let id = update.allocate();
                catalog.insert("Pages", Object::Reference(id));
                (id, true)
            }
        };

        let (kids, kids_id) = match root_dict.get("Kids") {
            None => (Vec::new(), None),
            Some(Object::Array(kids)) => (kids.clone(), None),
            Some(Object::Reference(id)) => match doc.resolve(*id)? {
                Object::Array(kids) => (kids, Some(*id)),
                _ => return Err(Error::InvalidInput("the page tree's /Kids is not an array")),
            },
            Some(_) => return Err(Error::InvalidInput("the page tree's /Kids is not an array")),
        };

        // The count of the root, or of the pages found when it is unusable.
        let stored = |obj: &Object<'a>| obj.as_i64().and_then(|c| usize::try_from(c).ok());
        let (count, count_id) = match root_dict.get("Count") {
            Some(Object::Reference(id)) => match stored(&doc.resolve(*id)?) {
                Some(count) => (count, Some(*id)),
                None => (doc.page_count()?, None),
            },
            Some(obj) => match stored(obj) {
                Some(count) => (count, None),
                None => (doc.page_count()?, None),
            },
            None => (doc.page_count()?, None),
        };
        if count.saturating_add(added) > MAX_PAGES {
            return Err(Error::LimitExceeded("page count"));
        }

        let parent = match added > INTERMEDIATE_NODE_THRESHOLD {
            true => update.allocate(),
            false => root,
        };
        Ok(PageTree {
            root,
            crop_box: root_dict.contains_key("CropBox"),
            rotate: root_dict.contains_key("Rotate"),
            root_changed: root_changed || kids_id.is_none() || count_id.is_none(),
            root_dict,
            kids,
            kids_id,
            count,
            count_id,
            parent,
        })
    }

    /// The start of a new page dictionary: `/Type`, `/Parent`, `/MediaBox`
    /// and, when the root sets them, the `/CropBox` (the media box) and
    /// `/Rotate` (0) that keep the page from inheriting the root's.
    pub(super) fn new_page(&self, media_box: &[f64; 4]) -> Dict<'static> {
        let mut page = page_dict(self.parent);
        page.insert(key("MediaBox"), numbers(media_box));
        if self.crop_box {
            page.insert(key("CropBox"), numbers(media_box));
        }
        if self.rotate {
            page.insert(key("Rotate"), Object::Integer(0));
        }
        page
    }

    /// Hangs the new pages, in order, at the end of the tree.
    pub(super) fn finish(mut self, update: &mut IncrementalUpdate<'_, 'a>, pages: Vec<ObjId>) {
        let added = pages.len();
        let refs = pages.into_iter().map(Object::Reference);
        if self.parent == self.root {
            self.kids.extend(refs);
        } else {
            let mut node = Dict::new();
            node.insert(key("Type"), name("Pages"));
            node.insert(key("Parent"), Object::Reference(self.root));
            node.insert(key("Kids"), Object::Array(refs.collect()));
            node.insert(key("Count"), Object::Integer(added as i64));
            update.set(self.parent, Object::Dictionary(node));
            self.kids.push(Object::Reference(self.parent));
        }

        match self.kids_id {
            Some(id) => update.set(id, Object::Array(self.kids)),
            None => self.root_dict.insert(key("Kids"), Object::Array(self.kids)),
        }
        let count = Object::Integer(self.count.saturating_add(added) as i64);
        match self.count_id {
            Some(id) => update.set(id, count),
            None => self.root_dict.insert(key("Count"), count),
        }
        if self.root_changed {
            update.set(self.root, Object::Dictionary(self.root_dict));
        }
    }
}
