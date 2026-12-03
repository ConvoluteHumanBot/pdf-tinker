//! Filling form fields: one incremental update with the new values.
//!
//! The update holds only what changes: each filled field, the widgets whose
//! appearance state (`/AS`) changes (or the `/Kids` array holding direct
//! ones) and, for [`AppearanceMode::NeedAppearances`], the AcroForm (or the
//! catalog, when the AcroForm is direct). The original bytes are never
//! modified, so earlier signatures keep covering what they signed.

use std::collections::HashSet;

use super::FieldValue;
use super::read;
use super::{FieldFlags, FieldType};
use crate::acroform::{self, DocMdpPermissions, Field};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, Object};
use crate::write::{IncrementalUpdate, text_string};

/// How filled text fields and choice fields (combo and list boxes) get
/// their appearance. Check boxes and radio buttons always use the
/// appearances the form already has (the value only selects one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum AppearanceMode {
    /// pdfrs writes a new appearance stream (`/AP`) for each widget of the
    /// filled field (default). Needed for PDF/A and for viewers that do not
    /// build appearances themselves.
    ///
    /// Not implemented yet: filling a text or choice field in this mode is
    /// an [`Error::Unsupported`].
    #[default]
    Generate,
    /// The widgets keep their old appearance and the AcroForm's
    /// `/NeedAppearances` is set, asking the viewer to build new ones. PDF
    /// 2.0 deprecates it and PDF/A forbids it; viewers that ignore it show
    /// the old appearance.
    NeedAppearances,
}

/// Options for [`fill`].
///
/// `#[non_exhaustive]`: build it with [`FillOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FillOptions {
    /// How text and choice fields get their appearance. Default:
    /// [`AppearanceMode::Generate`].
    pub appearances: AppearanceMode,
}

impl FillOptions {
    /// Sets how text and choice fields get their appearance.
    pub fn with_appearances(mut self, mode: AppearanceMode) -> Self {
        self.appearances = mode;
        self
    }
}

/// Fills form fields and returns the updated document: the original bytes
/// followed by one incremental update.
///
/// Each value names a field by its fully qualified name (as
/// [`Document::form_fields`] lists it):
///
/// - **Text field:** [`FieldValue::Text`]. Line breaks only in multiline
///   fields; at most `/MaxLen` characters. A stale rich-text value (`/RV`)
///   is removed.
/// - **Check box, radio button:** [`FieldValue::State`] with the name of a
///   widget's on state ([`FieldWidget::on_state`](super::FieldWidget::on_state)),
///   or an export value from the field's options, or `Off`. The widgets'
///   `/AS` follow: the widgets with that on state turn on (for radio buttons
///   without [`FieldFlags::RADIOS_IN_UNISON`], only the first), the others
///   off. Radio buttons with [`FieldFlags::NO_TOGGLE_TO_OFF`] cannot be
///   turned off.
/// - **Combo box, list box:** [`FieldValue::Choices`] (or
///   [`FieldValue::Text`] for one item) with export values or displayed
///   texts of the field's options; several only for list boxes with
///   [`FieldFlags::MULTI_SELECT`] (then `/I` lists the selected indices).
///   An editable combo box ([`FieldFlags::EDIT`]) also takes any text.
/// - [`FieldValue::None`] clears a field (a check box or radio button turns
///   off).
///
/// Push buttons have no value and signature fields are filled by signing:
/// both are refused, like unknown names and values of the wrong kind
/// ([`Error::FormField`], naming the field). Read-only fields
/// ([`FieldFlags::READ_ONLY`]) can be filled: the flag stops users, not
/// programs.
///
/// Refused documents: certified with no changes allowed (DocMDP P = 1,
/// [`Error::NotPermitted`]), fields locked by a signature (FieldMDP,
/// [`Error::NotPermitted`]), XFA forms ([`Error::Unsupported`]), and
/// damaged documents that had to be repaired ([`Error::InvalidInput`]).
///
/// Values are written as given: the form's JavaScript (formatting,
/// validation, calculated fields) is never run.
pub fn fill(doc: &Document<'_>, values: &[(&str, FieldValue)], options: &FillOptions) -> Result<Vec<u8>> {
    update(doc, values, options)?.write()
}

/// Like [`fill`], but returns only the new revision: the bytes to append to
/// the original document.
pub fn fill_appended(doc: &Document<'_>, values: &[(&str, FieldValue)], options: &FillOptions) -> Result<Vec<u8>> {
    update(doc, values, options)?.write_appended()
}

fn update<'d, 'a>(
    doc: &'d Document<'a>,
    values: &[(&str, FieldValue)],
    options: &FillOptions,
) -> Result<IncrementalUpdate<'d, 'a>> {
    let catalog = doc.catalog()?;
    let acroform_obj = catalog.get("AcroForm").cloned();
    let acroform = acroform_obj.as_ref().and_then(|a| doc.resolve_dict(a).ok());
    if acroform.as_ref().is_some_and(|a| a.contains_key("XFA")) {
        return Err(Error::Unsupported("XFA forms (the AcroForm has /XFA)"));
    }
    if acroform::docmdp_permissions(doc)? == Some(DocMdpPermissions::NoChanges) {
        return Err(Error::NotPermitted(
            "the certification signature allows no changes (DocMDP P = 1)",
        ));
    }
    let mut update = IncrementalUpdate::new(doc)?;
    let fields = acroform::fields(doc)?;
    let mut seen = HashSet::new();
    let mut needs_appearance = false;
    for (name, value) in values {
        let err = |reason| Error::FormField {
            field: (*name).to_owned(),
            reason,
        };
        if !seen.insert(*name) {
            return Err(err("given more than once"));
        }
        let field = fields
            .iter()
            .find(|f| f.name == *name)
            .ok_or_else(|| err("no field with this name"))?;
        if acroform::is_locked(doc, name)? {
            return Err(Error::NotPermitted("a field is locked by a signature (FieldMDP)"));
        }
        needs_appearance |= fill_field(doc, &mut update, field, value, &err)?;
    }
    if needs_appearance {
        match options.appearances {
            AppearanceMode::Generate => {
                return Err(Error::Unsupported(
                    "generated appearances for text and choice fields (not implemented yet: \
                     use AppearanceMode::NeedAppearances)",
                ));
            }
            AppearanceMode::NeedAppearances => {
                set_need_appearances(doc, &mut update, &catalog, acroform_obj, acroform)?;
            }
        }
    }
    Ok(update)
}

/// Puts `value` in the field. Returns whether its widgets need a new
/// appearance (text and choice fields).
fn fill_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &Field<'a>,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<bool> {
    let flags = read::flags(doc, field);
    let field_type = read::field_type(field.field_type.as_deref(), flags).ok_or_else(|| err("unknown field type"))?;
    let id = field
        .id
        .ok_or_else(|| err("the field is a direct object (not supported)"))?;
    let mut dict = field.dict.clone();
    let text_like = match field_type {
        FieldType::Text => {
            set_text(doc, field, &mut dict, flags, value, err)?;
            true
        }
        FieldType::CheckBox | FieldType::RadioButton => {
            set_state(doc, update, field, &mut dict, field_type, flags, value, err)?;
            false
        }
        FieldType::ComboBox | FieldType::ListBox => {
            set_choices(doc, field, &mut dict, field_type, flags, value, err)?;
            true
        }
        FieldType::PushButton => return Err(err("push buttons have no value")),
        FieldType::Signature => return Err(err("signature fields are filled by signing")),
    };
    update.set(id, Object::Dictionary(dict));
    Ok(text_like)
}

fn key(k: &str) -> Name<'static> {
    Name::new(k.as_bytes().to_vec())
}

/// Removes the field's own `key`, or, when an ancestor sets it (the field
/// would inherit it), overrides it with `empty`.
fn clear<'a>(field: &Field<'a>, dict: &mut Dict<'a>, k: &str, empty: Object<'a>) {
    if field.inherited.get(k).is_some() {
        dict.insert(key(k), empty);
    } else {
        dict.remove(k);
    }
}

fn set_text<'a>(
    doc: &Document<'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    flags: FieldFlags,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<()> {
    match value {
        FieldValue::Text(text) => {
            if !flags.contains(FieldFlags::MULTILINE) && text.contains(['\n', '\r']) {
                return Err(err("line breaks in a single-line text field"));
            }
            let max_len = field
                .get("MaxLen")
                .and_then(|m| doc.deref(m).ok()?.as_i64())
                .and_then(|m| usize::try_from(m).ok());
            if max_len.is_some_and(|max| text.chars().count() > max) {
                return Err(err("the text is longer than the field's /MaxLen"));
            }
            dict.insert(key("V"), text_string(text));
        }
        FieldValue::None => clear(field, dict, "V", text_string("")),
        _ => return Err(err("a text field takes FieldValue::Text")),
    }
    // The rich-text value would contradict the new plain one.
    dict.remove("RV");
    Ok(())
}

fn set_choices<'a>(
    doc: &Document<'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    field_type: FieldType,
    flags: FieldFlags,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<()> {
    let wanted: Vec<&str> = match value {
        FieldValue::Choices(items) => items.iter().map(String::as_str).collect(),
        FieldValue::Text(text) => vec![text.as_str()],
        FieldValue::None => Vec::new(),
        _ => return Err(err("a choice field takes FieldValue::Choices")),
    };
    let multi = field_type == FieldType::ListBox && flags.contains(FieldFlags::MULTI_SELECT);
    if wanted.len() > 1 && !multi {
        return Err(err("several values for a field without MultiSelect"));
    }
    let options = read::options(doc, &field.dict);
    let mut exports: Vec<String> = Vec::new();
    let mut indices: Vec<usize> = Vec::new();
    for item in wanted {
        // An export value, or else a displayed text.
        let index = options
            .iter()
            .position(|o| o.export == item)
            .or_else(|| options.iter().position(|o| o.display == item));
        match index {
            Some(i) => {
                if !indices.contains(&i) {
                    indices.push(i);
                    exports.push(options[i].export.clone());
                }
            }
            None if field_type == FieldType::ComboBox && flags.contains(FieldFlags::EDIT) => {
                exports.push(item.to_owned());
            }
            None => return Err(err("not one of the field's options")),
        }
    }
    match &exports[..] {
        [] => clear(field, dict, "V", Object::Array(Vec::new())),
        [one] => dict.insert(key("V"), text_string(one)),
        many => dict.insert(key("V"), Object::Array(many.iter().map(|e| text_string(e)).collect())),
    }
    // /I: the selected indices, for multiple selection (ISO 32000-1 Table
    // 231); anywhere else an old one would only contradict /V.
    indices.sort_unstable();
    if multi && !indices.is_empty() {
        let indices = indices.iter().map(|&i| Object::Integer(i as i64)).collect();
        dict.insert(key("I"), Object::Array(indices));
    } else {
        dict.remove("I");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn set_state<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    field_type: FieldType,
    flags: FieldFlags,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<()> {
    let requested = match value {
        FieldValue::State(state) => state.as_str(),
        FieldValue::None => "Off",
        _ => return Err(err("a check box or radio button takes FieldValue::State")),
    };
    let states: Vec<Option<Vec<u8>>> = read::widgets(doc, field)
        .iter()
        .map(|(_, widget)| read::on_state_name(doc, widget))
        .collect();
    let target: Option<Vec<u8>> = if requested == "Off" {
        None
    } else if states.iter().any(|s| s.as_deref() == Some(requested.as_bytes())) {
        Some(requested.as_bytes().to_vec())
    } else {
        // An export value (/Opt, PDF 1.4): the on state of the widget at
        // its position.
        let options = read::options(doc, &field.dict);
        let position = options.iter().position(|o| o.export == requested);
        Some(
            position
                .and_then(|i| states.get(i).cloned().flatten())
                .ok_or_else(|| err("not one of the field's on states or export values"))?,
        )
    };
    let radio = field_type == FieldType::RadioButton;
    if target.is_none() && radio && flags.contains(FieldFlags::NO_TOGGLE_TO_OFF) {
        return Err(err("radio buttons with NoToggleToOff cannot be turned off"));
    }
    let off = b"Off".to_vec();
    dict.insert(
        key("V"),
        Object::Name(Name::new(target.clone().unwrap_or_else(|| off.clone()))),
    );
    // Without RadiosInUnison, only one radio button with that state is on.
    let one_only = radio && !flags.contains(FieldFlags::RADIOS_IN_UNISON);
    let mut turned_on = false;
    update_widgets(doc, update, field, dict, |index, widget| {
        let Some(on) = states.get(index).cloned().flatten() else {
            return false; // No on-state appearance: nothing to select.
        };
        let on_now = target.as_deref() == Some(&on[..]) && !(one_only && turned_on);
        turned_on |= on_now;
        let state = if on_now { on } else { off.clone() };
        let current = widget.get("AS").and_then(|s| doc.deref(s).ok());
        if current.as_ref().and_then(Object::as_name) == Some(&state[..]) {
            return false;
        }
        widget.insert(key("AS"), Object::Name(Name::new(state)));
        true
    });
    Ok(())
}

/// Applies `change` to each widget of the field, in the order of
/// [`read::widgets`]; `change` returns whether it changed the widget.
/// Changed indirect widgets are rewritten; direct ones change inside their
/// `/Kids` array (rewritten, or the field's own copy in `dict`). A field
/// merged with its widget is `dict` itself.
fn update_widgets<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    mut change: impl FnMut(usize, &mut Dict<'a>) -> bool,
) {
    if field.widget_kids.is_empty() {
        change(0, dict);
        return;
    }
    let (array_id, mut items) = match dict.get("Kids").cloned() {
        Some(Object::Reference(id)) => match doc.deref(&Object::Reference(id)) {
            Ok(Object::Array(items)) => (Some(id), items),
            _ => return,
        },
        Some(Object::Array(items)) => (None, items),
        _ => return,
    };
    let mut index = 0;
    let mut direct_changed = false;
    for kid in &mut items {
        match kid {
            Object::Reference(id) => {
                let Ok(mut widget) = doc.resolve_dict(&Object::Reference(*id)) else {
                    continue;
                };
                if widget.contains_key("T") {
                    continue;
                }
                if change(index, &mut widget) {
                    update.set(*id, Object::Dictionary(widget));
                }
                index += 1;
            }
            Object::Dictionary(widget) if !widget.contains_key("T") => {
                direct_changed |= change(index, widget);
                index += 1;
            }
            _ => {}
        }
    }
    if direct_changed {
        match array_id {
            Some(id) => update.set(id, Object::Array(items)),
            None => dict.insert(key("Kids"), Object::Array(items)),
        }
    }
}

/// Sets the AcroForm's `/NeedAppearances` (unless already set): rewrites
/// the AcroForm, or the catalog when the AcroForm is a direct object.
fn set_need_appearances<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    catalog: &Dict<'a>,
    acroform_obj: Option<Object<'a>>,
    acroform: Option<Dict<'a>>,
) -> Result<()> {
    let mut form = acroform.ok_or(Error::InvalidInput("the document has no AcroForm"))?;
    let set = form.get("NeedAppearances").and_then(|v| doc.deref(v).ok()?.as_bool());
    if set == Some(true) {
        return Ok(());
    }
    form.insert(key("NeedAppearances"), Object::Boolean(true));
    match acroform_obj {
        Some(Object::Reference(id)) => update.set(id, Object::Dictionary(form)),
        _ => {
            let root = doc
                .trailer()
                .get("Root")
                .and_then(Object::as_reference)
                .ok_or(Error::InvalidInput("the catalog is not an indirect object"))?;
            let mut catalog = catalog.clone();
            catalog.insert(key("AcroForm"), Object::Dictionary(form));
            update.set(root, Object::Dictionary(catalog));
        }
    }
    Ok(())
}
