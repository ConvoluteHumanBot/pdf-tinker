//! Appending pages at the end of a document, as a new revision (incremental
//! update): pages of other PDF documents (or of the same one), whole
//! documents, and blank pages. Images come next.
//!
//! A separate strategy, like text extraction, signing and form editing: it
//! reads only what the operation needs. From the target: the catalog, the
//! root of the page tree, its signature fields (to check that the document
//! allows changes) and, when imported pages bring form fields or layers, its
//! AcroForm and optional content properties. From each source: the pages
//! imported and what they use. The original bytes are never modified: the
//! result is the original followed by one incremental update holding the
//! new objects, the root `/Pages` node with its new `/Kids` and `/Count` (or
//! the `/Kids` array and the `/Count` object, when they are indirect
//! objects) and only what else the imported pages need changed (see
//! [`append`]).
//!
//! This is about pages only, not ISO 32000 file attachments (embedded
//! files), which are a different feature.

mod catalog;
mod copy;
mod import;
mod tree;

use crate::acroform;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, ObjId, Object};
use crate::write::{IncrementalUpdate, name};

/// The smallest page side, in points (ISO 32000-1 Annex C, Table C.1).
const MIN_PAGE_SIDE: f64 = 3.0;
/// The largest page side, in points, at the default user unit (ISO 32000-1
/// Annex C, Table C.1).
const MAX_PAGE_SIDE: f64 = 14_400.0;

/// What to append: each source adds one or more pages, in order.
///
/// Build it with a constructor ([`Source::document`], [`Source::pages`],
/// [`Source::blank`]). Sources of other documents borrow them: `'s` is the
/// borrow, `'b` the lifetime of the document's bytes.
#[derive(Debug, Clone)]
pub struct Source<'s, 'b> {
    kind: Kind<'s, 'b>,
}

#[derive(Debug, Clone)]
enum Kind<'s, 'b> {
    Blank {
        width: f64,
        height: f64,
    },
    Pages {
        doc: &'s Document<'b>,
        /// `None`: every page.
        pages: Option<Vec<usize>>,
    },
}

impl<'s, 'b> Source<'s, 'b> {
    /// Every page of `doc`, in order. `doc` may be the document appended to
    /// (its pages are then copied).
    pub fn document(doc: &'s Document<'b>) -> Self {
        Source {
            kind: Kind::Pages { doc, pages: None },
        }
    }

    /// These pages of `doc` (0-based indices), in the order given. Each page
    /// may appear once: to import a page twice, use two sources.
    pub fn pages(doc: &'s Document<'b>, pages: impl IntoIterator<Item = usize>) -> Self {
        Source {
            kind: Kind::Pages {
                doc,
                pages: Some(pages.into_iter().collect()),
            },
        }
    }

    /// A blank page of `width` × `height` points (1 point = 1/72 inch): an
    /// A4 page is 595.276 × 841.89, a US Letter page 612 × 792.
    ///
    /// Each side must be between 3 and 14 400 points (ISO 32000-1 Annex C);
    /// [`append`] refuses other sizes ([`Error::InvalidInput`]).
    pub fn blank(width: f64, height: f64) -> Self {
        Source {
            kind: Kind::Blank { width, height },
        }
    }

    /// The indices of the pages this source adds (none for a blank page).
    fn indices(&self) -> Result<Vec<usize>> {
        match &self.kind {
            Kind::Blank { .. } => Ok(Vec::new()),
            Kind::Pages { pages: Some(pages), .. } => Ok(pages.clone()),
            Kind::Pages { doc, pages: None } => Ok((0..doc.page_count()?).collect()),
        }
    }

    /// How many pages this source adds.
    fn page_count(&self) -> Result<usize> {
        match &self.kind {
            Kind::Blank { .. } => Ok(1),
            Kind::Pages { pages: Some(pages), .. } => Ok(pages.len()),
            Kind::Pages { doc, pages: None } => doc.page_count(),
        }
    }
}

/// What happens to the annotations of pages imported from other documents
/// (links, comments, stamps, form fields...).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Annotations {
    /// Keep them working (default):
    ///
    /// - every annotation is copied, with `/P` set to its new page; popups,
    ///   replies and other links between imported annotations are kept;
    /// - links (and go-to actions) to a page imported by the same source
    ///   lead to its copy, named destinations becoming explicit ones; links
    ///   to pages not imported are dropped (a go-to action elsewhere, such
    ///   as a widget's, is removed);
    /// - form fields join the target's AcroForm: the field tree above each
    ///   imported widget is copied (without the widgets of pages not
    ///   imported) and its top-level field is added to `/Fields`. A
    ///   top-level field named like one the target has (or one appended
    ///   before it) is renamed `name_2`, `name_3`... (JavaScript that names
    ///   the field is not changed). The source AcroForm's `/DA` and `/Q`
    ///   are set on the top-level fields that inherited them, its `/DR`
    ///   resources the target lacks are added, its calculation order
    ///   (`/CO`) is appended, and its `/NeedAppearances` is carried over;
    /// - signed signature fields are copied unsigned, without their value
    ///   and appearance: a signature covers its source's bytes, it cannot
    ///   move.
    #[default]
    Keep,
    /// Draw them into the page content and drop them: the normal appearance
    /// (`/AP /N`, or the `/AS` state of it) of every annotation that is
    /// shown (not Hidden or NoView; popups excepted) is drawn fitted to its
    /// rectangle as viewers place it (ISO 32000-1 12.5.5), inside its
    /// optional content, as `form::flatten` draws widgets. Annotations
    /// without an appearance draw nothing: pdfrs does not generate
    /// appearances here (a form with `/NeedAppearances` can be flattened
    /// with `form::flatten` first). No fields are added to the target.
    Flatten,
    /// Drop them: the pages are imported without annotations and no fields
    /// are added to the target.
    Remove,
}

/// Options of [`append`].
///
/// `#[non_exhaustive]`: build it with [`AppendOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AppendOptions {
    /// What happens to the annotations of imported pages. Default:
    /// [`Annotations::Keep`].
    pub annotations: Annotations,
}

impl AppendOptions {
    /// Sets [`AppendOptions::annotations`].
    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.annotations = annotations;
        self
    }
}

/// Appends the pages of `sources`, in order, after the last page of `doc`
/// and returns the updated document: the original bytes followed by one
/// incremental update.
///
/// - **Page tree:** the new pages become the last kids of the root `/Pages`
///   node (more than 16 of them: kids of one new `/Pages` node, itself the
///   root's last kid), and the root's `/Count` grows by their number. The
///   rest of the tree is untouched.
/// - **Inherited attributes:** each new page sets its own `/MediaBox` and
///   `/Resources`, and its `/CropBox` and `/Rotate` when they are not the
///   defaults or when the root of the target's page tree sets them (the new
///   page must not inherit those).
/// - **Imported pages** are copies: the page dictionary with the source
///   page's attributes resolved through its page tree, and every object it
///   uses (content streams, resources, fonts, images...) copied with new
///   object numbers, once per source however many pages use it. Streams are
///   copied as stored. Not copied: the source's structure links
///   (`/StructParents`), article beads (`/B`), document parts, outlines,
///   named destinations (links are relinked, see [`Annotations::Keep`]),
///   page labels and logical structure. Annotations: see
///   [`AppendOptions::annotations`]. Optional content groups (layers) used
///   by imported pages join the target's `/OCProperties`, on or off as in
///   their source. When a source has a later PDF version than the target,
///   the catalog's `/Version` is raised to it.
/// - **What the update changes** besides the new objects: the root of the
///   page tree; with form fields, the AcroForm (or its `/Fields`, `/CO` and
///   `/DR` entries when they are indirect objects); with layers, the
///   optional content properties; the catalog only when one of those is new
///   or held directly by it, or the version rises.
///
/// Refused: an empty list of sources, sources that add no page, invalid
/// sizes, a page listed twice in one source, and damaged source documents
/// that had to be repaired ([`Error::InvalidInput`]); pages that do not
/// exist ([`Error::PageOutOfRange`]); certified documents (any DocMDP level,
/// [`Error::NotPermitted`]: no certification level allows adding pages);
/// damaged target documents ([`Error::InvalidInput`]); page trees whose root
/// is not a `/Pages` node ([`Error::InvalidInput`]); results with more than
/// a million pages, or copying more than two million objects
/// ([`Error::LimitExceeded`]). Documents with approval signatures only are
/// accepted: each signature keeps covering the revision it signed.
pub fn append(doc: &Document<'_>, sources: &[Source<'_, '_>], options: &AppendOptions) -> Result<Vec<u8>> {
    update(doc, sources, options)?.write()
}

/// Like [`append`], but returns only the new revision: the bytes to append
/// to the original document.
pub fn append_appended(doc: &Document<'_>, sources: &[Source<'_, '_>], options: &AppendOptions) -> Result<Vec<u8>> {
    update(doc, sources, options)?.write_appended()
}

fn update<'d, 'a>(
    doc: &'d Document<'a>,
    sources: &[Source<'_, '_>],
    options: &AppendOptions,
) -> Result<IncrementalUpdate<'d, 'a>> {
    let mut added = 0usize;
    for source in sources {
        check(source)?;
        added = added.saturating_add(source.page_count()?);
    }
    if added == 0 {
        return Err(Error::InvalidInput("nothing to append"));
    }
    if acroform::docmdp_permissions(doc)?.is_some() {
        return Err(Error::NotPermitted(
            "adding pages to a certified document is not a change a certification allows",
        ));
    }
    let mut update = IncrementalUpdate::new(doc)?;
    let mut catalog = catalog::CatalogEdit::load(doc)?;
    let tree = tree::PageTree::load(doc, &mut update, &mut catalog, added)?;
    let mut shared = import::Shared::new(copy::MAX_COPIED_OBJECTS);
    let mut pages = Vec::with_capacity(added);
    for source in sources {
        match &source.kind {
            Kind::Blank { width, height } => {
                let mut page = tree.new_page(&[0.0, 0.0, *width, *height]);
                page.insert(key("Resources"), Object::Dictionary(Dict::new()));
                pages.push(update.add(Object::Dictionary(page)));
            }
            Kind::Pages { doc: source_doc, .. } => {
                let indices = source.indices()?;
                let new = import::import(
                    doc,
                    &mut update,
                    &tree,
                    source_doc,
                    &indices,
                    options.annotations,
                    &mut shared,
                )?;
                pages.extend(new);
            }
        }
    }
    tree.finish(&mut update, pages);
    let import::Shared {
        form, layers, version, ..
    } = shared;
    form.write(doc, &mut update, &mut catalog);
    catalog::register_layers(doc, &mut update, &mut catalog, &layers);
    catalog::raise_version(doc, &mut catalog, version);
    catalog.write(&mut update)?;
    Ok(update)
}

/// Refuses sources that cannot be appended, before anything is written.
fn check(source: &Source<'_, '_>) -> Result<()> {
    match &source.kind {
        Kind::Blank { width, height } => {
            let valid = |side: f64| (MIN_PAGE_SIDE..=MAX_PAGE_SIDE).contains(&side);
            if !(valid(*width) && valid(*height)) {
                return Err(Error::InvalidInput(
                    "a page side must be between 3 and 14400 points (ISO 32000-1 Annex C)",
                ));
            }
        }
        Kind::Pages { doc, pages } => {
            if doc.is_repaired() {
                return Err(Error::InvalidInput(
                    "a damaged (repaired) document cannot be a source of pages",
                ));
            }
            if let Some(pages) = pages {
                let count = doc.page_count()?;
                if let Some(&index) = pages.iter().find(|&&i| i >= count) {
                    return Err(Error::PageOutOfRange { index, count });
                }
                let mut seen = std::collections::HashSet::new();
                if !pages.iter().all(|i| seen.insert(*i)) {
                    return Err(Error::InvalidInput(
                        "a page appears twice in one source (use another source to import it again)",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// A dictionary key.
fn key(k: &'static str) -> Name<'static> {
    Name::new(k.as_bytes())
}

/// An array of numbers (integers when integral).
fn numbers(values: &[f64]) -> Object<'static> {
    Object::Array(
        values
            .iter()
            .map(|&v| match v.fract() == 0.0 && v.abs() < 1e15 {
                true => Object::Integer(v as i64),
                false => Object::Real(v),
            })
            .collect(),
    )
}

/// `/Type /Page` and `/Parent`: the start of every new page dictionary.
fn page_dict(parent: ObjId) -> Dict<'static> {
    let mut page = Dict::new();
    page.insert(key("Type"), name("Page"));
    page.insert(key("Parent"), Object::Reference(parent));
    page
}
