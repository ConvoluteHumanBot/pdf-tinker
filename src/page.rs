//! Pages.

use crate::geom::Rect;
use crate::object::{Dict, ObjId};

/// A page, with inheritable attributes (resources, boxes, rotation)
/// resolved from the page tree.
#[derive(Debug, Clone)]
pub struct Page<'a> {
    index: usize,
    id: Option<ObjId>,
    dict: Dict<'a>,
    resources: Option<Dict<'a>>,
    media_box: Rect,
    crop_box: Rect,
    rotation: i32,
}

impl<'a> Page<'a> {
    pub(crate) fn new(
        index: usize,
        id: Option<ObjId>,
        dict: Dict<'a>,
        resources: Option<Dict<'a>>,
        media_box: Rect,
        crop_box: Rect,
        rotation: i32,
    ) -> Self {
        Page {
            index,
            id,
            dict,
            resources,
            media_box,
            crop_box,
            rotation,
        }
    }

    /// Zero-based page index.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Object id of the page dictionary (`None` for a direct object).
    pub fn id(&self) -> Option<ObjId> {
        self.id
    }

    /// The page dictionary.
    pub fn dict(&self) -> &Dict<'a> {
        &self.dict
    }

    /// The page's resource dictionary (possibly inherited).
    pub fn resources(&self) -> Option<&Dict<'a>> {
        self.resources.as_ref()
    }

    /// The media box (default US Letter if missing).
    pub fn media_box(&self) -> Rect {
        self.media_box
    }

    /// The crop box (defaults to the media box).
    pub fn crop_box(&self) -> Rect {
        self.crop_box
    }

    /// Display rotation in degrees: 0, 90, 180 or 270.
    pub fn rotation(&self) -> i32 {
        self.rotation
    }
}
