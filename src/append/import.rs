//! Importing pages of another document: the page dictionaries, with their
//! inherited attributes written on them, the objects they need (copied by
//! [`Copier`]) and their annotations, kept, flattened or removed
//! ([`Annotations`]).

use super::catalog::{FormMerge, field_name, layer_is_on, version};
use super::copy::{Copier, TopField};
use super::tree::PageTree;
use super::{Annotations, key, numbers};
use crate::document::Document;
use crate::error::Result;
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, Stream};
use crate::page::Page;
use crate::write::IncrementalUpdate;

/// Annotation flags that keep an annotation from being shown (ISO 32000-1
/// Table 165): Hidden and NoView.
const NOT_SHOWN: i64 = (1 << 1) | (1 << 5);
/// The NoRotate annotation flag (ISO 32000-1 Table 165).
const NO_ROTATE: i64 = 1 << 4;
/// Maximum depth of a field's `/Parent` chain.
const MAX_FIELD_DEPTH: usize = 32;
/// Page entries that are not copied as they are: written from the page's
/// resolved attributes, rebuilt (`/Contents`, `/Annots`), or links into the
/// source document (structure, article beads, document parts).
const PAGE_KEYS_NOT_COPIED: [&str; 11] = [
    "Type",
    "Parent",
    "MediaBox",
    "CropBox",
    "Rotate",
    "Resources",
    "Contents",
    "Annots",
    "StructParents",
    "B",
    "DPart",
];

/// State shared by the sources of one append.
pub(super) struct Shared {
    pub(super) form: FormMerge,
    /// Layers copied: (new object, on in its source's default configuration).
    pub(super) layers: Vec<(ObjId, bool)>,
    /// The latest version of the sources.
    pub(super) version: Option<(u32, u32)>,
    /// Objects the append may still copy.
    pub(super) budget: usize,
    /// The `q` stream opening the content of pages with flattened
    /// annotations.
    opening: Option<ObjId>,
}

impl Shared {
    pub(super) fn new(budget: usize) -> Self {
        Shared {
            form: FormMerge::default(),
            layers: Vec::new(),
            version: None,
            budget,
            opening: None,
        }
    }
}

/// Imports pages `indices` of `source`, in order; returns the new pages.
pub(super) fn import<'a, 'b>(
    target: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    tree: &PageTree<'a>,
    source: &Document<'b>,
    indices: &[usize],
    mode: Annotations,
    shared: &mut Shared,
) -> Result<Vec<ObjId>> {
    let mut copier = Copier::new(source, shared.budget);
    let mut pages = Vec::with_capacity(indices.len());
    for &index in indices {
        let page = source.page(index)?;
        let new = update.allocate();
        if let Some(id) = page.id() {
            copier.pages.insert(id, new);
        }
        pages.push((page, new));
    }

    // The annotations each page keeps (all, for flattening: those shown are
    // drawn).
    let mut annotations = Vec::with_capacity(pages.len());
    for (page, new) in &pages {
        let items = page_annotations(source, page);
        let items: Vec<Object<'b>> = match mode {
            Annotations::Keep => items.into_iter().filter(|a| !dead_link(&copier, a)).collect(),
            Annotations::Flatten => items,
            Annotations::Remove => Vec::new(),
        };
        if mode == Annotations::Keep {
            for id in items.iter().filter_map(Object::as_reference) {
                copier.annotations.insert(id, *new);
            }
        }
        annotations.push(items);
    }
    let tops = match mode {
        Annotations::Keep => collect_fields(target, &mut copier, &annotations, &mut shared.form),
        _ => Vec::new(),
    };

    for ((page, new), annots) in pages.iter().zip(annotations) {
        let dict = match mode {
            Annotations::Flatten => flattened_page(update, tree, &mut copier, page, &annots, shared),
            _ => page_dict(update, tree, &mut copier, page, &annots, *new),
        };
        update.set(*new, Object::Dictionary(dict));
    }
    if !tops.is_empty() {
        merge_default_resources(target, update, &mut copier, &mut shared.form);
    }
    copier.drain(update)?;

    if !tops.is_empty() {
        shared
            .form
            .fields
            .extend(tops.iter().filter_map(|&top| copier.copied(top)));
        let order = source_acroform(source)
            .and_then(|form| match form.get("CO").map(|c| source.deref(c)) {
                Some(Ok(Object::Array(items))) => Some(items),
                _ => None,
            })
            .unwrap_or_default();
        let order = order.iter().filter_map(Object::as_reference);
        shared
            .form
            .calculation_order
            .extend(order.filter_map(|id| copier.copied(id)));
    }
    for &(src, new) in &copier.layers {
        shared.layers.push((new, layer_is_on(source, src)));
    }
    shared.version = shared.version.max(version(source));
    shared.budget = copier.budget;
    Ok(pages.into_iter().map(|(_, new)| new).collect())
}

/// The items of a page's `/Annots`.
fn page_annotations<'b>(doc: &Document<'b>, page: &Page<'b>) -> Vec<Object<'b>> {
    match page.dict().get("Annots").map(|a| doc.deref(a)) {
        Some(Ok(Object::Array(items))) => items,
        _ => Vec::new(),
    }
}

/// Whether an annotation is a link to a page that is not imported (it is
/// dropped).
fn dead_link<'b>(copier: &Copier<'_, 'b>, annotation: &Object<'b>) -> bool {
    let doc = copier.doc;
    let Ok(dict) = doc.resolve_dict(annotation) else {
        return false;
    };
    if dict.get_name("Subtype") != Some(&b"Link"[..]) {
        return false;
    }
    if let Some(dest) = dict.get("Dest") {
        return copier.destination(dest).is_none();
    }
    let action = dict.get("A").and_then(|a| doc.resolve_dict(a).ok());
    match action {
        Some(a) if a.get_name("S") == Some(&b"GoTo"[..]) => a.get("D").is_none_or(|d| copier.destination(d).is_none()),
        _ => false,
    }
}

/// The source's AcroForm.
fn source_acroform<'b>(doc: &Document<'b>) -> Option<Dict<'b>> {
    doc.resolve_dict(doc.catalog().ok()?.get("AcroForm")?).ok()
}

/// Finds the form fields of the imported widgets (each widget's `/Parent`
/// chain), marks them for copying, names their top-level fields (renamed
/// when the target has a field of that name) and returns those, in order.
fn collect_fields<'b>(
    target: &Document<'_>,
    copier: &mut Copier<'_, 'b>,
    annotations: &[Vec<Object<'b>>],
    form: &mut FormMerge,
) -> Vec<ObjId> {
    let doc = copier.doc;
    let acroform = source_acroform(doc);
    let defaults: Vec<(&'static str, Object<'static>)> = ["DA", "Q"]
        .into_iter()
        .filter_map(|k| {
            let value = doc.deref(acroform.as_ref()?.get(k)?).ok()?;
            Some((k, value.into_owned()))
        })
        .collect();
    let mut tops = Vec::new();
    for widget in annotations.iter().flatten().filter_map(Object::as_reference) {
        let Ok(dict) = doc.resolve_dict(&Object::Reference(widget)) else {
            continue;
        };
        if dict.get_name("Subtype") != Some(&b"Widget"[..]) {
            continue;
        }
        let mut chain = Vec::new();
        let (mut field_type, mut value) = (None, None);
        let mut node = Some((widget, dict.clone()));
        while let Some((id, d)) = node.take() {
            if chain.contains(&id) || chain.len() > MAX_FIELD_DEPTH {
                break;
            }
            chain.push(id);
            field_type = field_type.or_else(|| d.get_name("FT").map(<[u8]>::to_vec));
            value = value.or_else(|| d.get("V").cloned());
            node = d
                .get("Parent")
                .and_then(Object::as_reference)
                .and_then(|p| Some((p, doc.resolve_dict(&Object::Reference(p)).ok()?)));
        }
        let is_field = chain.len() > 1 || dict.contains_key("FT") || dict.contains_key("T");
        let Some(&top) = chain.last().filter(|_| is_field) else {
            continue;
        };
        copier.fields.extend(&chain);
        if field_type.as_deref() == Some(&b"Sig"[..]) {
            form.signatures = true;
            if value.is_some_and(|v| doc.resolve_dict(&v).is_ok()) {
                copier.signed_widgets.insert(widget);
            }
        }
        if copier.tops.contains_key(&top) {
            continue;
        }
        let name = doc
            .resolve_dict(&Object::Reference(top))
            .ok()
            .and_then(|d| field_name(doc, &d));
        let rename = name.and_then(|n| Some(form.unique_name(target, &n)).filter(|new| *new != n));
        copier.tops.insert(
            top,
            TopField {
                rename,
                defaults: defaults.clone(),
            },
        );
        tops.push(top);
    }
    let need = acroform
        .as_ref()
        .and_then(|f| f.get("NeedAppearances"))
        .and_then(|v| doc.deref(v).ok()?.as_bool());
    form.need_appearances |= !tops.is_empty() && need == Some(true);
    tops
}

/// Adds the source AcroForm's default resources (`/DR`: the fonts that
/// fields' `/DA` name) to the target's, for each name it lacks.
fn merge_default_resources<'b>(
    target: &Document<'_>,
    update: &mut IncrementalUpdate<'_, '_>,
    copier: &mut Copier<'_, 'b>,
    form: &mut FormMerge,
) {
    let doc = copier.doc;
    let Some(dr) = source_acroform(doc).and_then(|f| doc.resolve_dict(f.get("DR")?).ok()) else {
        return;
    };
    for (category, sub) in dr.iter() {
        let Ok(sub) = doc.resolve_dict(sub) else { continue };
        for (resource, value) in sub.iter() {
            if form.has_resource(target, category.as_bytes(), resource.as_bytes()) {
                continue;
            }
            let value = copier.value(update, value);
            form.resources
                .push((category.clone().into_owned(), resource.clone().into_owned(), value));
        }
    }
}

/// The start of an imported page: the new page with the source page's
/// boxes and rotation (resolved through inheritance) and every entry that is
/// copied as it is.
fn page_start<'b>(
    update: &mut IncrementalUpdate<'_, '_>,
    tree: &PageTree<'_>,
    copier: &mut Copier<'_, 'b>,
    page: &Page<'b>,
) -> Dict<'static> {
    let corners = |r: Rect| [r.x0, r.y0, r.x1, r.y1];
    let media = page.media_box();
    let mut dict = tree.new_page(&corners(media));
    if page.crop_box() != media {
        dict.insert(key("CropBox"), numbers(&corners(page.crop_box())));
    }
    if page.rotation() != 0 {
        dict.insert(key("Rotate"), Object::Integer(i64::from(page.rotation())));
    }
    for (k, v) in page.dict().iter() {
        if PAGE_KEYS_NOT_COPIED.iter().any(|n| k == n) {
            continue;
        }
        let value = copier.value(update, v);
        dict.insert(k.clone().into_owned(), value);
    }
    dict
}

/// The page's resources: its own entry copied as it is (an indirect
/// dictionary stays shared), else the inherited ones as a direct dictionary.
fn resources<'b>(
    update: &mut IncrementalUpdate<'_, '_>,
    copier: &mut Copier<'_, 'b>,
    page: &Page<'b>,
) -> Object<'static> {
    match (page.dict().get("Resources"), page.resources()) {
        (Some(own), Some(_)) => copier.value(update, own),
        (_, Some(inherited)) => {
            Object::Dictionary(copier.dict(update, None, inherited, None, false).unwrap_or_default())
        }
        _ => Object::Dictionary(Dict::new()),
    }
}

/// An imported page whose annotations are kept (`annots`) or removed (none).
fn page_dict<'b>(
    update: &mut IncrementalUpdate<'_, '_>,
    tree: &PageTree<'_>,
    copier: &mut Copier<'_, 'b>,
    page: &Page<'b>,
    annots: &[Object<'b>],
    new: ObjId,
) -> Dict<'static> {
    let mut dict = page_start(update, tree, copier, page);
    let resources = resources(update, copier, page);
    dict.insert(key("Resources"), resources);
    if let Some(contents) = page.dict().get("Contents") {
        let contents = copier.value(update, contents);
        dict.insert(key("Contents"), contents);
    }
    let copied: Vec<Object<'static>> = annots
        .iter()
        .filter_map(|a| match a {
            Object::Reference(id) => Some(copier.reference(update, *id)),
            Object::Dictionary(d) => copier.dict(update, None, d, Some(new), false).map(Object::Dictionary),
            _ => None,
        })
        .filter(|a| !a.is_null())
        .collect();
    if !copied.is_empty() {
        dict.insert(key("Annots"), Object::Array(copied));
    }
    dict
}

/// An annotation's appearance to draw on a flattened page.
struct Drawn {
    xobject: Object<'static>,
    matrix: [f64; 6],
    layer: Option<Object<'static>>,
}

/// An imported page with its annotations flattened: the normal appearance
/// of each shown annotation drawn after the page's content (wrapped in
/// `q ... Q`), fitted to its rectangle as viewers place it (ISO 32000-1
/// 12.5.5), inside its optional content; no annotations.
fn flattened_page<'b>(
    update: &mut IncrementalUpdate<'_, '_>,
    tree: &PageTree<'_>,
    copier: &mut Copier<'_, 'b>,
    page: &Page<'b>,
    annots: &[Object<'b>],
    shared: &mut Shared,
) -> Dict<'static> {
    let doc = copier.doc;
    let mut drawn = Vec::new();
    for annot in annots {
        let Ok(dict) = doc.resolve_dict(annot) else { continue };
        if dict.get_name("Subtype") == Some(&b"Popup"[..]) {
            continue;
        }
        let flags = dict.get("F").and_then(|f| doc.deref(f).ok()?.as_i64()).unwrap_or(0);
        if flags & NOT_SHOWN != 0 {
            continue;
        }
        let Some([x0, y0, x1, y1]) = read_numbers::<4>(doc, &dict, "Rect") else {
            continue;
        };
        let rect = Rect::new(x0, y0, x1, y1);
        let Some((stream, appearance)) = normal_appearance(doc, &dict) else {
            continue;
        };
        let Some(mut matrix) = placement(doc, &appearance.dict, rect) else {
            continue;
        };
        if flags & NO_ROTATE != 0 {
            matrix = no_rotate(matrix, rect, page.rotation());
        }
        copier.forms.insert(stream);
        let xobject = copier.reference(update, stream);
        if xobject.is_null() {
            continue;
        }
        let layer = dict.get("OC").map(|oc| copier.value(update, oc));
        drawn.push(Drawn { xobject, matrix, layer });
    }
    if drawn.is_empty() {
        return page_dict(update, tree, copier, page, &[], ObjId::new(0, 0));
    }

    let mut dict = page_start(update, tree, copier, page);
    // The resources, with the XObject and Properties dictionaries direct
    // (they get new entries; an indirect one may be shared).
    let source_resources = page.resources().cloned().unwrap_or_default();
    let mut resources = Dict::new();
    let mut xobjects = Dict::new();
    let mut properties = Dict::new();
    for (k, v) in source_resources.iter() {
        match k.as_bytes() {
            b"XObject" | b"Properties" => {
                let target = if k == "XObject" { &mut xobjects } else { &mut properties };
                for (n, item) in doc.resolve_dict(v).unwrap_or_default().iter() {
                    let item = copier.value(update, item);
                    target.insert(n.clone().into_owned(), item);
                }
            }
            _ => {
                let value = copier.value(update, v);
                resources.insert(k.clone().into_owned(), value);
            }
        }
    }
    let mut content = String::from("Q\n");
    let (mut next_x, mut next_p) = (0, 0);
    for Drawn { xobject, matrix, layer } in drawn {
        let x = fresh_name(&xobjects, "PdfrsAnnot", &mut next_x);
        xobjects.insert(Name::new(x.clone().into_bytes()), xobject);
        if let Some(layer) = &layer {
            let p = fresh_name(&properties, "PdfrsOC", &mut next_p);
            properties.insert(Name::new(p.clone().into_bytes()), layer.clone());
            content.push_str(&format!("/OC /{p} BDC\n"));
        }
        let m: Vec<String> = matrix.iter().map(|&v| num(v)).collect();
        content.push_str(&format!("q {} cm /{x} Do Q\n", m.join(" ")));
        if layer.is_some() {
            content.push_str("EMC\n");
        }
    }
    resources.insert(key("XObject"), Object::Dictionary(xobjects));
    if !properties.is_empty() {
        resources.insert(key("Properties"), Object::Dictionary(properties));
    }
    dict.insert(key("Resources"), Object::Dictionary(resources));

    let opening = *shared
        .opening
        .get_or_insert_with(|| update.add(Object::Stream(Stream::new(Dict::new(), &b"q\n"[..]))));
    let mut parts = vec![Object::Reference(opening)];
    match page.dict().get("Contents").map(|c| doc.deref(c)) {
        Some(Ok(Object::Array(items))) => parts.extend(items.iter().map(|i| copier.value(update, i))),
        Some(Ok(_)) => {
            let own = page.dict().get("Contents").map(|c| copier.value(update, c));
            parts.extend(own);
        }
        _ => {}
    }
    let closing = update.add(Object::Stream(Stream::new(Dict::new(), content.into_bytes())));
    parts.push(Object::Reference(closing));
    dict.insert(key("Contents"), Object::Array(parts));
    dict
}

/// `N` numbers in the array `dict[k]`.
fn read_numbers<'b, const N: usize>(doc: &Document<'b>, dict: &Dict<'b>, k: &str) -> Option<[f64; N]> {
    let array = doc.deref(dict.get(k)?).ok()?;
    let items = array.as_array()?;
    if items.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (o, item) in out.iter_mut().zip(items) {
        *o = doc.deref(item).ok()?.as_f64()?;
    }
    Some(out)
}

/// The normal appearance stream of an annotation (`/AP /N`, the state
/// `/AS` selects when it has several) and its object.
fn normal_appearance<'b>(doc: &Document<'b>, annot: &Dict<'b>) -> Option<(ObjId, Stream<'b>)> {
    let ap = doc.resolve_dict(annot.get("AP")?).ok()?;
    let normal = ap.get("N")?;
    let id = match normal {
        Object::Reference(id) => match doc.resolve(*id).ok()? {
            Object::Stream(_) => Some(*id),
            Object::Dictionary(states) => state(doc, annot, &states),
            _ => None,
        },
        Object::Dictionary(states) => state(doc, annot, states),
        _ => None,
    }?;
    match doc.resolve(id).ok()? {
        Object::Stream(s) => Some((id, s)),
        _ => None,
    }
}

/// The appearance of the annotation's state (`/AS`) among `states`.
fn state<'b>(doc: &Document<'b>, annot: &Dict<'b>, states: &Dict<'b>) -> Option<ObjId> {
    let current = doc.deref(annot.get("AS")?).ok()?;
    states.get_bytes(current.as_name()?)?.as_reference()
}

/// The matrix that draws an appearance (its `/BBox` transformed by its
/// `/Matrix`) fitted to the annotation's rectangle (ISO 32000-1 12.5.5), in
/// page space. `None` for an empty box or rectangle. (The same algorithm as
/// form flattening, `form::flatten`.)
fn placement<'b>(doc: &Document<'b>, appearance: &Dict<'b>, rect: Rect) -> Option<[f64; 6]> {
    let [x0, y0, x1, y1] = read_numbers::<4>(doc, appearance, "BBox")?;
    let [a, b, c, d, e, f] = read_numbers::<6>(doc, appearance, "Matrix").unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let corners = [(x0, y0), (x0, y1), (x1, y0), (x1, y1)].map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
    let bounds = Rect::new(
        corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
        corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
    );
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !(ok(bounds.width()) && ok(bounds.height()) && ok(rect.width()) && ok(rect.height())) {
        return None;
    }
    let sx = rect.width() / bounds.width();
    let sy = rect.height() / bounds.height();
    let m = [sx, 0.0, 0.0, sy, rect.x0 - sx * bounds.x0, rect.y0 - sy * bounds.y0];
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// The placement `m` of a NoRotate annotation on a page displayed turned by
/// `rotation` degrees clockwise: turned back by as much about the upper-left
/// corner of its rectangle (ISO 32000-1 12.5.3), so it stays upright on
/// screen as viewers show it.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_for_content() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(-0.0000001), "0");
        assert_eq!(num(1.0 / 3.0), "0.333333");
    }

    #[test]
    fn no_rotate_keeps_the_upper_left_corner() {
        let rect = Rect::new(10.0, 20.0, 30.0, 60.0);
        let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        assert_eq!(no_rotate(identity, rect, 0), identity);
        let m = no_rotate(identity, rect, 90);
        // The corner (10, 60) maps to itself.
        let (x, y) = (m[0] * 10.0 + m[2] * 60.0 + m[4], m[1] * 10.0 + m[3] * 60.0 + m[5]);
        assert!((x - 10.0).abs() < 1e-9 && (y - 60.0).abs() < 1e-9);
    }
}
