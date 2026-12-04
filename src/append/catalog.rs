//! Changes to the target's document-level dictionaries: the catalog (written
//! once, at the end, if anything changed it), the AcroForm that receives
//! the fields of imported pages, the optional content properties that
//! receive their layers, and the version.

use std::collections::HashSet;

use super::key;
use crate::acroform;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, ObjId, Object};
use crate::write::{IncrementalUpdate, name};

/// The catalog as the update leaves it.
pub(super) struct CatalogEdit<'a> {
    id: Option<ObjId>,
    pub(super) dict: Dict<'a>,
    changed: bool,
}

impl<'a> CatalogEdit<'a> {
    pub(super) fn load(doc: &Document<'a>) -> Result<Self> {
        Ok(CatalogEdit {
            id: doc.trailer().get("Root").and_then(Object::as_reference),
            dict: doc.catalog()?,
            changed: false,
        })
    }

    /// Sets an entry of the catalog itself.
    pub(super) fn insert(&mut self, k: &'static str, value: Object<'a>) {
        self.dict.insert(key(k), value);
        self.changed = true;
    }

    /// Writes the catalog if it changed.
    pub(super) fn write(self, update: &mut IncrementalUpdate<'_, 'a>) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        let id = self
            .id
            .ok_or(Error::InvalidInput("the catalog is not an indirect object"))?;
        update.set(id, Object::Dictionary(self.dict));
        Ok(())
    }
}

/// Sets `dict[k]` to `value`: when the entry is an indirect object, that
/// object is rewritten in place and `dict` is unchanged (returns `false`);
/// otherwise `dict` changes (returns `true`).
pub(super) fn set_in_place<'a>(
    update: &mut IncrementalUpdate<'_, 'a>,
    dict: &mut Dict<'a>,
    k: &'static str,
    value: Object<'a>,
) -> bool {
    match dict.get(k) {
        Some(Object::Reference(id)) => {
            update.set(*id, value);
            false
        }
        _ => {
            dict.insert(key(k), value);
            true
        }
    }
}

/// The items of the array `dict[k]` (empty if missing or not an array).
fn array<'a>(doc: &Document<'a>, dict: &Dict<'a>, k: &str) -> Vec<Object<'a>> {
    match dict.get(k).map(|v| doc.deref(v)) {
        Some(Ok(Object::Array(items))) => items,
        _ => Vec::new(),
    }
}

/// What imported pages add to the target's interactive form.
#[derive(Default)]
pub(super) struct FormMerge {
    /// The names of the target's top-level fields and of the fields added
    /// so far (loaded on first use).
    taken: Option<HashSet<String>>,
    /// New top-level fields, for `/Fields`.
    pub(super) fields: Vec<ObjId>,
    /// New calculation-order entries, for `/CO`.
    pub(super) calculation_order: Vec<ObjId>,
    /// Default resources added: (category, name, value).
    pub(super) resources: Vec<(Name<'static>, Name<'static>, Object<'static>)>,
    /// An imported form needs its appearances generated.
    pub(super) need_appearances: bool,
    /// Signature fields were imported.
    pub(super) signatures: bool,
}

impl FormMerge {
    /// A top-level name for an imported field called `wanted` that no other
    /// top-level field has: `wanted`, else `wanted_2`, `wanted_3`... The
    /// name returned is taken.
    pub(super) fn unique_name(&mut self, target: &Document<'_>, wanted: &str) -> String {
        let taken = self.taken.get_or_insert_with(|| top_level_names(target));
        let mut candidate = wanted.to_owned();
        let mut n = 1u32;
        while taken.contains(&candidate) {
            n = n.saturating_add(1);
            candidate = format!("{wanted}_{n}");
        }
        taken.insert(candidate.clone());
        candidate
    }

    /// Whether the target's default resources (or those added so far) have
    /// `name` in `category`.
    pub(super) fn has_resource(&self, target: &Document<'_>, category: &[u8], resource: &[u8]) -> bool {
        let added = self
            .resources
            .iter()
            .any(|(c, n, _)| c.as_bytes() == category && n.as_bytes() == resource);
        added || target_resources(target, category).is_some_and(|d| d.get_bytes(resource).is_some())
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.resources.is_empty() && !self.need_appearances && !self.signatures
    }

    /// Writes the target's AcroForm with the additions: the AcroForm (or
    /// its `/Fields`, `/CO`, `/DR` and `/DR` categories, when indirect) is
    /// rewritten; a new or direct AcroForm changes the catalog.
    pub(super) fn write<'a>(
        self,
        target: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        catalog: &mut CatalogEdit<'a>,
    ) {
        if self.is_empty() {
            return;
        }
        let form_obj = catalog.dict.get("AcroForm").cloned();
        let mut form = form_obj
            .as_ref()
            .and_then(|f| target.resolve_dict(f).ok())
            .unwrap_or_default();
        let mut changed = false;
        if !self.fields.is_empty() {
            let mut fields = array(target, &form, "Fields");
            fields.extend(self.fields.iter().map(|&id| Object::Reference(id)));
            changed |= set_in_place(update, &mut form, "Fields", Object::Array(fields));
        }
        if !self.calculation_order.is_empty() {
            let mut order = array(target, &form, "CO");
            order.extend(self.calculation_order.iter().map(|&id| Object::Reference(id)));
            changed |= set_in_place(update, &mut form, "CO", Object::Array(order));
        }
        if !self.resources.is_empty() {
            let dr_obj = form.get("DR").cloned();
            let mut dr = dr_obj
                .as_ref()
                .and_then(|d| target.resolve_dict(d).ok())
                .unwrap_or_default();
            let mut dr_changed = false;
            let mut categories: Vec<&Name<'static>> = Vec::new();
            for (category, _, _) in &self.resources {
                if !categories.contains(&category) {
                    categories.push(category);
                }
            }
            for category in categories {
                let sub_obj = dr.get_bytes(category.as_bytes()).cloned();
                let mut sub = sub_obj
                    .as_ref()
                    .and_then(|s| target.resolve_dict(s).ok())
                    .unwrap_or_default();
                for (_, n, value) in self.resources.iter().filter(|(c, _, _)| c == category) {
                    sub.insert(n.clone(), value.clone());
                }
                match sub_obj {
                    Some(Object::Reference(id)) => update.set(id, Object::Dictionary(sub)),
                    _ => {
                        dr.insert(category.clone(), Object::Dictionary(sub));
                        dr_changed = true;
                    }
                }
            }
            match (dr_obj, dr_changed) {
                (Some(Object::Reference(id)), true) => update.set(id, Object::Dictionary(dr)),
                (_, true) => {
                    form.insert(key("DR"), Object::Dictionary(dr));
                    changed = true;
                }
                _ => {}
            }
        }
        let flag = |doc: &Document<'a>, form: &Dict<'a>, k: &str| form.get(k).and_then(|v| doc.deref(v).ok());
        if self.need_appearances && flag(target, &form, "NeedAppearances").and_then(|v| v.as_bool()) != Some(true) {
            form.insert(key("NeedAppearances"), Object::Boolean(true));
            changed = true;
        }
        if self.signatures {
            let flags = flag(target, &form, "SigFlags").and_then(|v| v.as_i64()).unwrap_or(0);
            if flags & 1 == 0 {
                form.insert(key("SigFlags"), Object::Integer(flags | 1));
                changed = true;
            }
        }
        if !changed {
            return;
        }
        match form_obj {
            Some(Object::Reference(id)) => update.set(id, Object::Dictionary(form)),
            Some(_) => catalog.insert("AcroForm", Object::Dictionary(form)),
            None => {
                let id = update.add(Object::Dictionary(form));
                catalog.insert("AcroForm", Object::Reference(id));
            }
        }
    }
}

/// The `/T` of the target's top-level fields.
fn top_level_names(target: &Document<'_>) -> HashSet<String> {
    let Ok(catalog) = target.catalog() else {
        return HashSet::new();
    };
    let Some(form) = catalog.get("AcroForm").and_then(|f| target.resolve_dict(f).ok()) else {
        return HashSet::new();
    };
    array(target, &form, "Fields")
        .iter()
        .filter_map(|f| target.resolve_dict(f).ok())
        .filter_map(|f| field_name(target, &f))
        .collect()
}

/// A field's partial name (`/T`).
pub(super) fn field_name<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<String> {
    let t = doc.deref(field.get("T")?).ok()?;
    t.as_string().map(acroform::text)
}

/// The target AcroForm's default resources of one category.
fn target_resources<'a>(target: &Document<'a>, category: &[u8]) -> Option<Dict<'a>> {
    let catalog = target.catalog().ok()?;
    let form = target.resolve_dict(catalog.get("AcroForm")?).ok()?;
    let dr = target.resolve_dict(form.get("DR")?).ok()?;
    target.resolve_dict(dr.get_bytes(category)?).ok()
}

/// Adds optional content groups (layers) of imported pages to the target's
/// `/OCProperties`: to `/OCGs`, to the default configuration's `/OFF` (or
/// `/ON`, when its base state is OFF) so each starts as it did in its
/// source, and to its `/Order` when it has one, so viewers list them.
pub(super) fn register_layers<'a>(
    target: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    catalog: &mut CatalogEdit<'a>,
    layers: &[(ObjId, bool)],
) {
    if layers.is_empty() {
        return;
    }
    let refs = |pick: &dyn Fn(bool) -> bool| -> Vec<Object<'a>> {
        layers
            .iter()
            .filter(|(_, on)| pick(*on))
            .map(|&(id, _)| Object::Reference(id))
            .collect()
    };
    let props_obj = catalog.dict.get("OCProperties").cloned();
    let mut props = props_obj
        .as_ref()
        .and_then(|p| target.resolve_dict(p).ok())
        .unwrap_or_default();
    let mut changed = false;
    let mut groups = array(target, &props, "OCGs");
    groups.extend(refs(&|_| true));
    changed |= set_in_place(update, &mut props, "OCGs", Object::Array(groups));

    let d_obj = props.get("D").cloned();
    let mut config = d_obj
        .as_ref()
        .and_then(|d| target.resolve_dict(d).ok())
        .unwrap_or_default();
    let mut config_changed = d_obj.is_none();
    let base_off = config.get_name("BaseState") == Some(&b"OFF"[..]);
    let (k, listed) = match base_off {
        true => ("ON", refs(&|on| on)),
        false => ("OFF", refs(&|on| !on)),
    };
    if !listed.is_empty() {
        let mut items = array(target, &config, k);
        items.extend(listed);
        config_changed |= set_in_place(update, &mut config, k, Object::Array(items));
    }
    if config.contains_key("Order") {
        let mut order = array(target, &config, "Order");
        order.extend(refs(&|_| true));
        config_changed |= set_in_place(update, &mut config, "Order", Object::Array(order));
    }
    if config_changed {
        match d_obj {
            Some(Object::Reference(id)) => update.set(id, Object::Dictionary(config)),
            _ => {
                props.insert(key("D"), Object::Dictionary(config));
                changed = true;
            }
        }
    }
    if changed {
        match props_obj {
            Some(Object::Reference(id)) => update.set(id, Object::Dictionary(props)),
            _ => catalog.insert("OCProperties", Object::Dictionary(props)),
        }
    }
}

/// Whether a layer of `doc` is on in its default configuration.
pub(super) fn layer_is_on<'a>(doc: &Document<'a>, layer: ObjId) -> bool {
    let config = doc
        .catalog()
        .ok()
        .and_then(|c| doc.resolve_dict(c.get("OCProperties")?).ok())
        .and_then(|p| doc.resolve_dict(p.get("D")?).ok());
    let Some(config) = config else {
        return true;
    };
    let listed = |k: &str| array(doc, &config, k).iter().any(|o| o.as_reference() == Some(layer));
    match config.get_name("BaseState") {
        Some(b"OFF") => listed("ON"),
        _ => !listed("OFF"),
    }
}

/// A document's PDF version: the later of its header and its catalog's
/// `/Version` (ISO 32000-1 7.2.2), as (major, minor).
pub(super) fn version(doc: &Document<'_>) -> Option<(u32, u32)> {
    let parse = |s: &[u8]| {
        let s = std::str::from_utf8(s).ok()?;
        let (major, minor) = s.split_once('.')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    };
    let header = doc.version().and_then(|v| parse(v.as_bytes()));
    let catalog = doc
        .catalog()
        .ok()
        .and_then(|c| c.get("Version").and_then(|v| doc.deref(v).ok()))
        .and_then(|v| v.as_name().and_then(parse));
    header.max(catalog)
}

/// Raises the target's version to `needed` with the catalog's `/Version`
/// (ISO 32000-1 7.2.2) when it is lower: imported pages may use features of
/// their source's version.
pub(super) fn raise_version(target: &Document<'_>, catalog: &mut CatalogEdit<'_>, needed: Option<(u32, u32)>) {
    let Some(needed) = needed else { return };
    if version(target).is_some_and(|current| current >= needed) {
        return;
    }
    catalog.insert("Version", name(&format!("{}.{}", needed.0, needed.1)));
}
