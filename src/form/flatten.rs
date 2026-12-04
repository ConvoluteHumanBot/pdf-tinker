//! Flattening form fields (drawing their appearance into the page content)
//! and removing them: one incremental update.
//!
//! The update holds only what changes: the pages that lose widgets (or
//! their `/Annots` arrays when indirect) — when flattening, with a new
//! content stream and their resources —, the field dictionaries or `/Kids`
//! arrays that lose fields, and the AcroForm (or the catalog, when the
//! AcroForm is direct) when its `/Fields`, `/CO` or `/XFA` change. The
//! original bytes are never modified.

use std::collections::{HashMap, HashSet};

use super::appearance::{self, Generated, Job, Shown, normal_appearance, numbers};
use super::fill::{drop_xfa, key, write_acroform};
use super::read;
use super::structure::{Marking, Role, Structure};
use super::{FieldFlags, FieldType, FieldValue};
use crate::acroform::{self, Field};
use crate::appearance::pdfa::embedded_fonts_required;
use crate::appearance::truetype::TrueTypeFont;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, Stream};
use crate::page::Page;
use crate::write::{IncrementalUpdate, name};

/// Maximum depth of the field tree walked when removing fields (as when
/// reading it).
const MAX_FIELD_DEPTH: usize = 32;
/// Annotation flags that keep a widget from being shown (ISO 32000-1
/// Table 165): Hidden and NoView.
const NOT_SHOWN: i64 = (1 << 1) | (1 << 5);
/// The NoRotate annotation flag (ISO 32000-1 Table 165).
const NO_ROTATE: i64 = 1 << 4;

/// Options for [`flatten`], [`flatten_all_except`] and [`remove`].
///
/// `#[non_exhaustive]`: build it with [`FlattenOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct FlattenOptions {
    /// The font for the appearances pdfrs generates before flattening (text
    /// and choice fields without an appearance, or all of them when the
    /// AcroForm's `/NeedAppearances` is true), with the same rules as
    /// [`FillOptions::font`](super::FillOptions::font). Default: none.
    pub font: Option<TrueTypeFont>,
    /// Whether to remove the XFA form (`/XFA`) of a hybrid form. Default:
    /// `false`, XFA forms are refused ([`Error::Unsupported`]), as when
    /// filling (see [`FillOptions::remove_xfa`](super::FillOptions::remove_xfa)).
    pub remove_xfa: bool,
}

impl FlattenOptions {
    /// Sets the font for generated appearances (see [`FlattenOptions::font`]).
    pub fn with_font(mut self, font: TrueTypeFont) -> Self {
        self.font = Some(font);
        self
    }

    /// Sets whether the XFA form of a hybrid form is removed (see
    /// [`FlattenOptions::remove_xfa`]).
    pub fn with_remove_xfa(mut self, remove: bool) -> Self {
        self.remove_xfa = remove;
        self
    }
}

/// Flattens form fields: draws each widget's appearance into its page's
/// content, then removes the fields and their widgets. Every other field is
/// left as it is. Returns the updated document: the original bytes
/// followed by one incremental update.
///
/// `names` are fully qualified field names (as [`Document::form_fields`]
/// lists them); a name also covers the fields below it (`address` covers
/// `address.city`). Unknown names are an [`Error::FormField`]. With no
/// names the document is returned unchanged.
///
/// What is drawn, as a viewer shows the widget (ISO 32000-1 12.5.5):
///
/// - the normal appearance (`/AP /N`; for check boxes and radio buttons, the
///   state `/AS` selects), its `/BBox` and `/Matrix` fitted to the widget's
///   `/Rect`, inside the widget's optional content (`/OC`) if it has one;
/// - for text and choice fields without an appearance, or all of them when
///   the AcroForm's `/NeedAppearances` is true, an appearance generated
///   from the current value first, as [`AppearanceMode::Generate`](super::AppearanceMode::Generate)
///   does (see [`FlattenOptions::font`]);
/// - nothing for hidden widgets (Hidden or NoView flag) and widgets without
///   an appearance: they are only removed.
///
/// The page's original content is wrapped in `q ... Q`, so the appearances
/// are drawn in the page's default coordinates; the page gets its own copy
/// of its (possibly inherited) resources with the appearances added.
///
/// Refused: signed signature fields ([`Error::FormField`]: the signature
/// would be lost), fields locked by a signature (FieldMDP) and certified
/// documents ([`Error::NotPermitted`]: no certification allows changing
/// page content), XFA forms unless [`FlattenOptions::remove_xfa`]
/// ([`Error::Unsupported`]), and damaged documents that had to be repaired
/// ([`Error::InvalidInput`]). Approval signatures stay valid (the bytes
/// they cover are kept), but validators report that the pages changed after
/// signing.
///
/// Tagged documents keep their logical structure (ISO 32000-1 14.7): a
/// widget's structure element (found through its `/StructParent`) now
/// holds the drawing as marked content (`/Form <</MCID n>> BDC … EMC`,
/// mapped in the page's parent-tree entry) instead of the widget, with the
/// `/PrintField` attributes of a non-interactive field (`/Role`, and
/// `/Checked` for buttons). Drawings of widgets without a structure element
/// are artifacts. A widget drawn as nothing leaves its element, and an
/// element left empty leaves its parent, as with [`remove`], and its `/ID`
/// leaves the ID tree. Only the parent-tree and ID-tree nodes whose
/// entries change are rewritten. A structure tree root that is a direct
/// object in the catalog becomes an indirect object when it changes.
///
/// A widget with the NoRotate flag on a rotated page is drawn turned back by
/// the page's rotation about the upper-left corner of its rectangle, so it
/// stays upright on screen as viewers show it (ISO 32000-1 12.5.3).
pub fn flatten(doc: &Document<'_>, names: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::Only(names), true, options, false)
}

/// Like [`flatten`], but returns only the new revision: the bytes to append
/// to the original document (empty when there is nothing to flatten).
pub fn flatten_appended(doc: &Document<'_>, names: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::Only(names), true, options, true)
}

/// Flattens every field except those in `keep` (and the fields below them),
/// as [`flatten`] does. With an empty `keep`, the whole form.
///
/// Unknown names in `keep` are an [`Error::FormField`]. Signature fields
/// and fields locked by a signature (FieldMDP) are always kept. With
/// nothing to flatten the document is returned unchanged.
pub fn flatten_all_except(doc: &Document<'_>, keep: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::AllExcept(keep), true, options, false)
}

/// Like [`flatten_all_except`], but returns only the new revision (empty
/// when there is nothing to flatten).
pub fn flatten_all_except_appended(doc: &Document<'_>, keep: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::AllExcept(keep), true, options, true)
}

/// Removes form fields and their widgets without drawing anything: what
/// they showed disappears from the pages. Names, refusals and output as for
/// [`flatten`] ([`FlattenOptions::font`] is not used). In tagged documents
/// the widgets leave their structure elements and the parent tree; an
/// element left empty leaves its parent.
pub fn remove(doc: &Document<'_>, names: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::Only(names), false, options, false)
}

/// Like [`remove`], but returns only the new revision (empty when there is
/// nothing to remove).
pub fn remove_appended(doc: &Document<'_>, names: &[&str], options: &FlattenOptions) -> Result<Vec<u8>> {
    run(doc, Selection::Only(names), false, options, true)
}

#[derive(Clone, Copy)]
enum Selection<'n> {
    /// These fields (and those below them).
    Only(&'n [&'n str]),
    /// Every field but these (and those below them), signature and locked
    /// fields.
    AllExcept(&'n [&'n str]),
}

fn run(
    doc: &Document<'_>,
    selection: Selection<'_>,
    flatten: bool,
    options: &FlattenOptions,
    appended: bool,
) -> Result<Vec<u8>> {
    match (update(doc, selection, flatten, options)?, appended) {
        (Some(update), false) => update.write(),
        (Some(update), true) => update.write_appended(),
        (None, false) => Ok(doc.data().to_vec()),
        (None, true) => Ok(Vec::new()),
    }
}

/// Whether the field `name` is `given` or below it.
fn covers(name: &str, given: &str) -> bool {
    name == given || name.strip_prefix(given).is_some_and(|rest| rest.starts_with('.'))
}

/// The fields to flatten or remove.
fn select<'f, 'a>(doc: &Document<'a>, fields: &'f [Field<'a>], selection: Selection<'_>) -> Result<Vec<&'f Field<'a>>> {
    let given = match selection {
        Selection::Only(names) | Selection::AllExcept(names) => names,
    };
    if let Some(unknown) = given.iter().find(|g| !fields.iter().any(|f| covers(&f.name, g))) {
        return Err(Error::FormField {
            field: (*unknown).to_owned(),
            reason: "no field with this name",
        });
    }
    let mut out = Vec::new();
    for field in fields {
        let named = given.iter().any(|g| covers(&field.name, g));
        let signature = field.field_type.as_deref() == Some(&b"Sig"[..]);
        let err = |reason| Error::FormField {
            field: field.name.clone(),
            reason,
        };
        match selection {
            Selection::Only(_) => {
                if !named {
                    continue;
                }
                let signed = field.dict.get("V").is_some_and(|v| doc.resolve_dict(v).is_ok());
                if signature && signed {
                    return Err(err("a signed signature field cannot be flattened or removed"));
                }
                if acroform::is_locked(doc, &field.name)? {
                    return Err(Error::NotPermitted("a field is locked by a signature (FieldMDP)"));
                }
            }
            Selection::AllExcept(_) => {
                if named || signature || acroform::is_locked(doc, &field.name)? {
                    continue;
                }
            }
        }
        if field.id.is_none() {
            return Err(err("the field is a direct object (not supported)"));
        }
        out.push(field);
    }
    Ok(out)
}

fn update<'d, 'a>(
    doc: &'d Document<'a>,
    selection: Selection<'_>,
    flatten: bool,
    options: &FlattenOptions,
) -> Result<Option<IncrementalUpdate<'d, 'a>>> {
    // Refused like `fill` (repaired documents), also with nothing to do.
    let mut update = IncrementalUpdate::new(doc)?;
    let fields = acroform::fields(doc)?;
    let selected = select(doc, &fields, selection)?;
    if selected.is_empty() {
        return Ok(None);
    }
    if acroform::docmdp_permissions(doc)?.is_some() {
        return Err(Error::NotPermitted(
            "flattening or removing fields is not a change a certification allows",
        ));
    }
    let catalog = doc.catalog()?;
    let acroform_obj = catalog.get("AcroForm").cloned();
    let acroform = acroform_obj.as_ref().and_then(|a| doc.resolve_dict(a).ok());
    // The AcroForm as this update leaves it, written once if it changes.
    let mut form = acroform.clone();
    let mut form_changed = drop_xfa(
        doc,
        &catalog,
        form.as_mut(),
        options.remove_xfa,
        false,
        "XFA forms (the AcroForm has /XFA): set FlattenOptions::remove_xfa to flatten or remove AcroForm fields",
    )?;

    let mut gone_fields: HashSet<ObjId> = HashSet::new();
    let mut gone_widgets: HashSet<ObjId> = HashSet::new();
    for field in &selected {
        gone_fields.extend(field.id);
        gone_widgets.extend(read::widgets(doc, field).into_iter().filter_map(|(id, _)| id));
    }
    let generated = match flatten {
        true => regenerate(doc, &mut update, acroform.as_ref(), &selected, options)?,
        false => HashMap::new(),
    };

    let mut pages = Pages {
        flatten,
        gone: &gone_widgets,
        generated: &generated,
        roles: &roles(doc, &selected),
        copies: HashMap::new(),
        opening: None,
        structure: Structure::load(doc),
    };
    for page in doc.pages() {
        pages.update_page(doc, &mut update, &page?)?;
    }
    let structure = pages.structure.take();

    // The field tree without the fields, and the calculation order.
    if let Some(form) = form.as_mut() {
        form_changed |= prune_array(doc, &mut update, form, "Fields", |update, items| {
            prune(doc, update, items, &gone_fields, 0, &mut HashSet::new())
        });
        form_changed |= prune_array(doc, &mut update, form, "CO", |_, items| {
            let before = items.len();
            let kept: Vec<Object<'a>> = items
                .into_iter()
                .filter(|i| !i.as_reference().is_some_and(|id| gone_fields.contains(&id)))
                .collect();
            let changed = kept.len() != before;
            (kept, changed)
        });
    }
    if let (true, Some(form)) = (form_changed, form) {
        write_acroform(doc, &mut update, &catalog, acroform_obj, form)?;
    }
    // Last: a direct structure root rewrites the catalog as left above.
    if let Some(structure) = structure {
        structure.write(&mut update);
    }
    Ok(Some(update))
}

/// Prunes the array `form[k]` with `pruner` (which returns the items kept
/// and whether any went): an indirect array is rewritten in place (returns
/// `false`), a direct one changes `form` (returns `true`).
fn prune_array<'d, 'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'d, 'a>,
    form: &mut Dict<'a>,
    k: &str,
    pruner: impl FnOnce(&mut IncrementalUpdate<'d, 'a>, Vec<Object<'a>>) -> (Vec<Object<'a>>, bool),
) -> bool {
    let Some(value) = form.get(k).cloned() else {
        return false;
    };
    let Ok(Object::Array(items)) = doc.deref(&value) else {
        return false;
    };
    let (kept, changed) = pruner(update, items);
    if !changed {
        return false;
    }
    match value {
        Object::Reference(id) => {
            update.set(id, Object::Array(kept));
            false
        }
        _ => {
            form.insert(key(k), Object::Array(kept));
            true
        }
    }
}

/// Removes the fields in `gone` from an array of fields (`/Fields` or a
/// `/Kids`), recursively; a field left without child fields goes too.
/// Changed indirect fields and `/Kids` arrays are rewritten; changed direct
/// fields are returned in place. Returns the items kept and whether any
/// changed.
fn prune<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    items: Vec<Object<'a>>,
    gone: &HashSet<ObjId>,
    depth: usize,
    visited: &mut HashSet<ObjId>,
) -> (Vec<Object<'a>>, bool) {
    let mut kept = Vec::with_capacity(items.len());
    let mut changed = false;
    for item in items {
        if let Some(id) = item.as_reference() {
            if gone.contains(&id) {
                changed = true;
                continue;
            }
            if !visited.insert(id) {
                kept.push(item);
                continue;
            }
        }
        let kids = match doc.resolve_dict(&item) {
            Ok(dict) if depth < MAX_FIELD_DEPTH => dict.get("Kids").cloned().map(|k| (dict, k)),
            _ => None,
        };
        let Some((mut dict, kids)) = kids else {
            kept.push(item);
            continue;
        };
        let Ok(Object::Array(children)) = doc.deref(&kids) else {
            kept.push(item);
            continue;
        };
        // Only fields with child fields (kids with /T) can lose some; the
        // kids of a terminal field are its widgets.
        if !children
            .iter()
            .any(|k| doc.resolve_dict(k).is_ok_and(|d| d.contains_key("T")))
        {
            kept.push(item);
            continue;
        }
        let (left, sub_changed) = prune(doc, update, children, gone, depth + 1, visited);
        if !sub_changed {
            kept.push(item);
            continue;
        }
        if left.is_empty() {
            changed = true;
            continue;
        }
        match (kids, item) {
            (Object::Reference(array), item) => {
                update.set(array, Object::Array(left));
                kept.push(item);
            }
            (_, Object::Reference(id)) => {
                dict.insert(key("Kids"), Object::Array(left));
                update.set(id, Object::Dictionary(dict));
                kept.push(Object::Reference(id));
            }
            _ => {
                dict.insert(key("Kids"), Object::Array(left));
                kept.push(Object::Dictionary(dict));
                changed = true;
            }
        }
    }
    (kept, changed)
}

/// Generates the appearances flattening needs (see [`flatten`]): per
/// widget, the new stream.
fn regenerate<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    acroform: Option<&Dict<'a>>,
    selected: &[&Field<'a>],
    options: &FlattenOptions,
) -> Result<HashMap<ObjId, Generated<'a>>> {
    let need_appearances = acroform
        .and_then(|a| a.get("NeedAppearances"))
        .and_then(|v| doc.deref(v).ok()?.as_bool())
        == Some(true);
    let mut jobs = Vec::new();
    for &field in selected {
        let flags = read::flags(doc, field);
        let Some(field_type) = read::field_type(field.field_type.as_deref(), flags) else {
            continue;
        };
        if !matches!(field_type, FieldType::Text | FieldType::ComboBox | FieldType::ListBox) {
            continue;
        }
        let Some(id) = field.id else { continue };
        let widgets = read::widgets(doc, field);
        if !need_appearances && widgets.iter().all(|(_, w)| normal_appearance(doc, w).is_some()) {
            continue;
        }
        jobs.push(Job {
            field,
            id,
            dict: field.dict.clone(),
            field_type,
            flags,
            shown: shown_now(doc, field, field_type, flags),
        });
    }
    let mut generated = HashMap::new();
    if jobs.is_empty() {
        return Ok(generated);
    }
    let required = embedded_fonts_required(doc);
    for (job, streams) in appearance::generate_streams(doc, update, acroform, jobs, options.font.as_ref(), required)? {
        for ((id, _), stream) in read::widgets(doc, job.field).into_iter().zip(streams) {
            if let (Some(id), Some(stream)) = (id, stream) {
                generated.insert(id, stream);
            }
        }
    }
    Ok(generated)
}

/// The `/PrintField` role of each widget of the fields (for the structure
/// elements of flattened widgets).
fn roles<'a>(doc: &Document<'a>, selected: &[&Field<'a>]) -> HashMap<ObjId, Role> {
    let mut roles = HashMap::new();
    for &field in selected {
        let flags = read::flags(doc, field);
        let field_type = read::field_type(field.field_type.as_deref(), flags);
        for (id, widget) in read::widgets(doc, field) {
            let on = || {
                let state = widget.get("AS").and_then(|s| doc.deref(s).ok());
                Some(state.as_ref().and_then(Object::as_name).is_some_and(|s| s != b"Off"))
            };
            let role = match field_type {
                Some(FieldType::Text | FieldType::ComboBox | FieldType::ListBox) => Role {
                    role: "tv",
                    checked: None,
                },
                Some(FieldType::CheckBox) => Role {
                    role: "cb",
                    checked: on(),
                },
                Some(FieldType::RadioButton) => Role {
                    role: "rb",
                    checked: on(),
                },
                Some(FieldType::PushButton) => Role {
                    role: "pb",
                    checked: None,
                },
                _ => continue,
            };
            if let Some(id) = id {
                roles.insert(id, role);
            }
        }
    }
    roles
}

/// What a text or choice field shows now, from its current value.
fn shown_now<'a>(doc: &Document<'a>, field: &Field<'a>, field_type: FieldType, flags: FieldFlags) -> Shown {
    let values = match read::value(doc, field.get("V"), field_type) {
        FieldValue::Text(t) => vec![t],
        FieldValue::Choices(c) => c,
        _ => Vec::new(),
    };
    if field_type == FieldType::Text {
        let text = values.into_iter().next().unwrap_or_default();
        // A stored value may break lines in a single-line field (filling
        // refuses that): shown on one line.
        if !flags.contains(FieldFlags::MULTILINE) {
            return Shown::Text(text.replace("\r\n", " ").replace(['\r', '\n'], " "));
        }
        return Shown::Text(text);
    }
    let options = read::options(doc, &field.dict);
    if field_type == FieldType::ComboBox {
        // The selected item's text, or the typed text.
        let first = values.into_iter().next().unwrap_or_default();
        let display = options.iter().find(|o| o.export == first).map(|o| o.display.clone());
        return Shown::Text(display.unwrap_or(first));
    }
    let mut selected: Vec<usize> = options
        .iter()
        .enumerate()
        .filter(|(_, o)| values.contains(&o.export))
        .map(|(i, _)| i)
        .collect();
    selected.dedup();
    Shown::List {
        items: options.into_iter().map(|o| o.display).collect(),
        selected,
    }
}

/// The matrix that draws an appearance (its `/BBox` transformed by its
/// `/Matrix`) fitted to the widget's rectangle (ISO 32000-1 12.5.5), in
/// page space. `None` for an empty box or rectangle.
fn placement<'a>(doc: &Document<'a>, appearance: &Dict<'a>, rect: Rect) -> Option<[f64; 6]> {
    let [x0, y0, x1, y1] = numbers::<4>(doc, appearance, "BBox")?;
    let [a, b, c, d, e, f] = numbers::<6>(doc, appearance, "Matrix").unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let corners = [(x0, y0), (x0, y1), (x1, y0), (x1, y1)].map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
    let box_ = Rect::new(
        corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
        corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
    );
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !(ok(box_.width()) && ok(box_.height()) && ok(rect.width()) && ok(rect.height())) {
        return None;
    }
    let sx = rect.width() / box_.width();
    let sy = rect.height() / box_.height();
    let m = [sx, 0.0, 0.0, sy, rect.x0 - sx * box_.x0, rect.y0 - sy * box_.y0];
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// The placement `m` of a NoRotate widget on a page displayed turned by
/// `rotation` degrees clockwise: turned back (counterclockwise) by as much
/// about the upper-left corner of its rectangle, which stays where it is
/// (ISO 32000-1 12.5.3), so the appearance is upright on screen.
fn no_rotate(m: [f64; 6], rect: Rect, rotation: i32) -> [f64; 6] {
    let (cos, sin) = match rotation {
        90 => (0.0, 1.0),
        180 => (-1.0, 0.0),
        270 => (0.0, -1.0),
        _ => return m,
    };
    let [a, b, c, d, e, f] = m;
    let (px, py) = (rect.x0, rect.y1);
    let (ex, fy) = (e - px, f - py);
    [
        a * cos - b * sin,
        a * sin + b * cos,
        c * cos - d * sin,
        c * sin + d * cos,
        ex * cos - fy * sin + px,
        ex * sin + fy * cos + py,
    ]
}

/// A number for a content stream: at most six decimals, no trailing zeros.
fn num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

/// A resource name not used in `dict`: `prefix` and a number.
fn fresh_name(dict: &Dict<'_>, prefix: &str, next: &mut usize) -> String {
    loop {
        *next += 1;
        let candidate = format!("{prefix}{next}");
        if !dict.contains_key(&candidate) {
            return candidate;
        }
    }
}

/// The page-by-page part of the update.
struct Pages<'g, 'a> {
    flatten: bool,
    /// The widgets that go.
    gone: &'g HashSet<ObjId>,
    /// Generated appearances, by widget.
    generated: &'g HashMap<ObjId, Generated<'a>>,
    /// The `/PrintField` role of each widget.
    roles: &'g HashMap<ObjId, Role>,
    /// Appearance streams copied to add `/Subtype /Form`, by original.
    copies: HashMap<ObjId, ObjId>,
    /// The shared `q` content stream opening flattened pages.
    opening: Option<ObjId>,
    /// The structure tree of a tagged document.
    structure: Option<Structure<'a>>,
}

impl<'a> Pages<'_, 'a> {
    /// Removes the page's widgets that go and, when flattening, draws them.
    fn update_page(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        page: &Page<'a>,
    ) -> Result<()> {
        let Some(annots) = page.dict().get("Annots").cloned() else {
            return Ok(());
        };
        let Ok(Object::Array(items)) = doc.deref(&annots) else {
            return Ok(());
        };
        let leaving = |item: &Object<'_>| item.as_reference().is_some_and(|id| self.gone.contains(&id));
        if !items.iter().any(leaving) {
            return Ok(());
        }
        let page_id = page.id().ok_or(Error::InvalidInput("a page is a direct object"))?;
        let (left, kept): (Vec<Object<'a>>, Vec<Object<'a>>) = items.into_iter().partition(leaving);
        let mut dict = page.dict().clone();
        let mut page_changed = false;
        match annots {
            Object::Reference(array) => update.set(array, Object::Array(kept)),
            _ => {
                dict.insert(key("Annots"), Object::Array(kept));
                page_changed = true;
            }
        }
        let widgets: Vec<ObjId> = left.iter().filter_map(Object::as_reference).collect();
        if self.flatten {
            page_changed |= self.draw(doc, update, page, &widgets, &mut dict);
        } else {
            for &id in &widgets {
                self.unstructure(doc, id);
            }
        }
        if page_changed {
            update.set(page_id, Object::Dictionary(dict));
        }
        Ok(())
    }

    /// Draws the widgets' appearances after the page's content; returns
    /// whether anything was drawn (and `dict`, the page, changed).
    fn draw(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        page: &Page<'a>,
        widgets: &[ObjId],
        dict: &mut Dict<'a>,
    ) -> bool {
        let mut resources = page.resources().cloned().unwrap_or_default();
        let sub = |k: &str| -> Dict<'a> {
            resources
                .get(k)
                .and_then(|d| doc.resolve_dict(d).ok())
                .unwrap_or_default()
        };
        let (mut xobjects, mut properties) = (sub("XObject"), sub("Properties"));
        let (mut next_x, mut next_p) = (0, 0);
        let mut content = String::from("Q\n");
        let mut drawn = false;
        let mut marked = false;
        for &id in widgets {
            let Ok(widget) = doc.resolve_dict(&Object::Reference(id)) else {
                continue;
            };
            let Some((stream, m)) = self.appearance(doc, update, id, &widget, page.rotation()) else {
                // Nothing to draw: for the structure, as if removed.
                self.unstructure(doc, id);
                continue;
            };
            let xobject = fresh_name(&xobjects, "PdfrsFm", &mut next_x);
            xobjects.insert(Name::new(xobject.clone().into_bytes()), Object::Reference(stream));
            let marking = match self.structure.as_mut() {
                Some(s) => s.flattened(doc, page, dict, id, &widget, self.roles.get(&id).copied()),
                None => Marking::Untagged,
            };
            let (open, close) = marking.operators();
            content.push_str(&String::from_utf8_lossy(&open));
            let oc = widget.get("OC").cloned();
            if let Some(oc) = oc.clone() {
                let property = fresh_name(&properties, "PdfrsOC", &mut next_p);
                properties.insert(Name::new(property.clone().into_bytes()), oc);
                content.push_str(&format!("/OC /{property} BDC\n"));
                marked = true;
            }
            let m: Vec<String> = m.iter().map(|&v| num(v)).collect();
            content.push_str(&format!("q {} cm /{xobject} Do Q\n", m.join(" ")));
            if oc.is_some() {
                content.push_str("EMC\n");
            }
            content.push_str(close);
            drawn = true;
        }
        if !drawn {
            return false;
        }
        resources.insert(key("XObject"), Object::Dictionary(xobjects));
        if marked {
            resources.insert(key("Properties"), Object::Dictionary(properties));
        }
        dict.insert(key("Resources"), Object::Dictionary(resources));

        let opening = *self
            .opening
            .get_or_insert_with(|| update.add(Object::Stream(Stream::new(Dict::new(), &b"q\n"[..]))));
        let closing = update.add(Object::Stream(Stream::new(Dict::new(), content.into_bytes())));
        let mut parts = vec![Object::Reference(opening)];
        match dict.get("Contents") {
            Some(Object::Reference(id)) => match doc.resolve(*id) {
                Ok(Object::Array(items)) => parts.extend(items),
                _ => parts.push(Object::Reference(*id)),
            },
            Some(Object::Array(items)) => parts.extend(items.iter().cloned()),
            _ => {}
        }
        parts.push(Object::Reference(closing));
        dict.insert(key("Contents"), Object::Array(parts));
        true
    }

    /// The form XObject to draw for a shown widget and the matrix placing
    /// it; `None` for a hidden widget or one without a usable appearance.
    /// `rotation` is the page's (see [`no_rotate`]).
    fn appearance(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        id: ObjId,
        widget: &Dict<'a>,
        rotation: i32,
    ) -> Option<(ObjId, [f64; 6])> {
        let flags = widget.get("F").and_then(|f| doc.deref(f).ok()?.as_i64()).unwrap_or(0);
        let rect = read::rect(doc, widget).filter(|_| flags & NOT_SHOWN == 0)?;
        let (stream, appearance) = match self.generated.get(&id) {
            Some((stream, dict)) => (*stream, dict.clone()),
            None => {
                let (stream, s) = normal_appearance(doc, widget)?;
                placement(doc, &s.dict, rect)?;
                (self.form_xobject(update, stream, &s), s.dict)
            }
        };
        let m = placement(doc, &appearance, rect)?;
        match flags & NO_ROTATE != 0 {
            true => Some((stream, no_rotate(m, rect, rotation))),
            false => Some((stream, m)),
        }
    }

    /// The widget leaves the structure tree (removed, or drawn as nothing).
    fn unstructure(&mut self, doc: &Document<'a>, id: ObjId) {
        if let (Some(structure), Ok(widget)) = (self.structure.as_mut(), doc.resolve_dict(&Object::Reference(id))) {
            structure.removed(doc, id, &widget);
        }
    }

    /// The appearance stream as a form XObject: itself, or a copy with
    /// `/Subtype /Form` when it lacks it (some writers omit it from
    /// appearance streams; `Do` needs it).
    fn form_xobject(&mut self, update: &mut IncrementalUpdate<'_, 'a>, id: ObjId, stream: &Stream<'a>) -> ObjId {
        if stream.dict.get_name("Subtype") == Some(&b"Form"[..]) {
            return id;
        }
        *self.copies.entry(id).or_insert_with(|| {
            let mut copy = stream.clone();
            copy.dict.insert(key("Subtype"), name("Form"));
            update.add(Object::Stream(copy))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cover_the_fields_below() {
        assert!(covers("a", "a"));
        assert!(covers("a.b", "a"));
        assert!(covers("a.b.c", "a.b"));
        assert!(!covers("ab", "a"));
        assert!(!covers("a", "a.b"));
    }

    #[test]
    fn numbers_for_content() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(-0.0000001), "0");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(1.0 / 3.0), "0.333333");
    }
}
