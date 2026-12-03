//! Filling form fields: one incremental update with the new values.
//!
//! The update holds only what changes: each filled field, the widgets whose
//! appearance state (`/AS`) changes (or the `/Kids` array holding direct
//! ones) and, for [`AppearanceMode::NeedAppearances`], the AcroForm (or the
//! catalog, when the AcroForm is direct). The original bytes are never
//! modified, so earlier signatures keep covering what they signed.

use std::collections::HashSet;

use super::appearance::{self, Job, Shown};
use super::read;
use super::{FieldFlags, FieldType, FieldValue, FormField};
use crate::acroform::{self, DocMdpPermissions, Field};
use crate::appearance::pdfa::{embedded_fonts_required, pdfa_part};
use crate::appearance::truetype::TrueTypeFont;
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
    /// Fonts (pdfrs bundles none, so the caller fills the gaps):
    ///
    /// - With [`FillOptions::font`], every text is drawn with it (embedded
    ///   once for all fields), except where the field's own font is an
    ///   embedded font that can draw it.
    /// - Without, the field's font (`/DA`) when pdfrs can use it: a simple
    ///   font with WinAnsiEncoding and widths that is not a subset, or
    ///   standard Helvetica or Courier (not embedded).
    /// - In a PDF/A or PDF/UA document (`pdfaid:part` or `pdfuaid:part` in
    ///   its XMP metadata), only embedded fonts: a field font that is not embedded needs
    ///   [`FillOptions::font`].
    ///
    /// Text no available font can draw (characters outside WinAnsiEncoding,
    /// a subset font, a missing caller glyph) is an error
    /// ([`Error::FormField`], [`Error::MissingGlyph`]), never a substitute.
    ///
    /// Layout follows the field: alignment (`/Q`), multiline (wrapped,
    /// top-aligned), comb (one character per cell), list boxes (rows from
    /// `/TI`, selected rows highlighted), password (`*`), background and
    /// border (`/MK`, `/BS`), rotation (`/MK /R`). An automatic size (`0`
    /// in `/DA`) is the largest that fits (multiline and list boxes: at
    /// most 12 points), at least 4 points. Text that does not fit (at the
    /// `/DA` size, or at 4 points) is refused with an [`Error::FormField`],
    /// never cut, as for visible signatures. List boxes show the rows that
    /// fit from `/TI` on: the others are scrolled, not cut.
    #[default]
    Generate,
    /// The widgets keep their old appearance and the AcroForm's
    /// `/NeedAppearances` is set, asking the viewer to build new ones. PDF
    /// 2.0 deprecates it; viewers that ignore it show the old appearance.
    /// PDF/A forbids it: refused in a PDF/A document
    /// ([`Error::Unsupported`]).
    NeedAppearances,
}

/// Options for [`fill`].
///
/// `#[non_exhaustive]`: build it with [`FillOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct FillOptions {
    /// How text and choice fields get their appearance. Default:
    /// [`AppearanceMode::Generate`].
    pub appearances: AppearanceMode,
    /// The font for generated appearances (see [`AppearanceMode::Generate`]),
    /// needed for text the field's font cannot draw and, in PDF/A and PDF/UA
    /// documents, for fields whose font is not embedded. Embedded once, as a subset when
    /// its license allows, in the form PDF/A requires. Default: none.
    pub font: Option<TrueTypeFont>,
    /// Whether read-only fields ([`FieldFlags::READ_ONLY`]) may be filled.
    /// Default: `false`, they are refused ([`Error::FormField`]).
    pub fill_read_only: bool,
    /// Whether to remove the XFA form (`/XFA`) of a hybrid form, so that
    /// every viewer shows the filled AcroForm fields. Default: `false`, XFA
    /// forms are refused ([`Error::Unsupported`]). Dynamic XFA forms (the
    /// catalog's `/NeedsRendering` is true) are always refused, and so is the
    /// removal in a certified document ([`Error::NotPermitted`]: it is not a
    /// change a certification allows).
    pub remove_xfa: bool,
}

impl FillOptions {
    /// Sets how text and choice fields get their appearance.
    pub fn with_appearances(mut self, mode: AppearanceMode) -> Self {
        self.appearances = mode;
        self
    }

    /// Sets the font for generated appearances (see [`FillOptions::font`]).
    pub fn with_font(mut self, font: TrueTypeFont) -> Self {
        self.font = Some(font);
        self
    }

    /// Sets whether read-only fields may be filled (see
    /// [`FillOptions::fill_read_only`]).
    pub fn with_fill_read_only(mut self, allow: bool) -> Self {
        self.fill_read_only = allow;
        self
    }

    /// Sets whether the XFA form of a hybrid form is removed (see
    /// [`FillOptions::remove_xfa`]).
    pub fn with_remove_xfa(mut self, remove: bool) -> Self {
        self.remove_xfa = remove;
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
/// ([`Error::FormField`], naming the field). So are read-only fields
/// ([`FieldFlags::READ_ONLY`]) unless [`FillOptions::fill_read_only`] is set.
///
/// Refused documents: certified with no changes allowed (DocMDP P = 1,
/// [`Error::NotPermitted`]), fields locked by a signature (FieldMDP,
/// [`Error::NotPermitted`]), XFA forms unless [`FillOptions::remove_xfa`]
/// ([`Error::Unsupported`]), and damaged documents that had to be repaired
/// ([`Error::InvalidInput`]).
///
/// Values are written as given: the form's JavaScript (formatting,
/// validation, calculated fields) is never run.
pub fn fill(doc: &Document<'_>, values: &[(&str, FieldValue)], options: &FillOptions) -> Result<Vec<u8>> {
    update(doc, values, options, false)?.write()
}

/// Like [`fill`], but returns only the new revision: the bytes to append to
/// the original document.
pub fn fill_appended(doc: &Document<'_>, values: &[(&str, FieldValue)], options: &FillOptions) -> Result<Vec<u8>> {
    update(doc, values, options, false)?.write_appended()
}

/// Resets form fields to their default values (`/DV`; without one a field
/// is cleared, a check box or radio button turns off), like a viewer's
/// reset-form action (ISO 32000-1 12.7.5.3). Returns the updated document,
/// as [`fill`] does.
///
/// - `Some(names)`: exactly these fields, checked like [`fill`] (unknown
///   names, push buttons, signature fields, read-only and locked fields are
///   refused).
/// - `None`: every field that [`fill`] could change and whose value is not
///   already its default. Push buttons, signature fields, fields locked by a
///   signature (FieldMDP) and, unless [`FillOptions::fill_read_only`],
///   read-only fields are left as they are.
///
/// Radio buttons with [`FieldFlags::NO_TOGGLE_TO_OFF`] turn off when their
/// default is off, as in a viewer. With nothing to reset the document is
/// returned unchanged (no new revision).
pub fn reset(doc: &Document<'_>, names: Option<&[&str]>, options: &FillOptions) -> Result<Vec<u8>> {
    let values = reset_values(doc, names, options)?;
    // Refused like `fill` (repaired documents), also with nothing to reset.
    IncrementalUpdate::new(doc)?;
    if values.is_empty() {
        return Ok(doc.data().to_vec());
    }
    update(doc, &borrowed(&values), options, true)?.write()
}

/// Like [`reset`], but returns only the new revision (empty when there is
/// nothing to reset).
pub fn reset_appended(doc: &Document<'_>, names: Option<&[&str]>, options: &FillOptions) -> Result<Vec<u8>> {
    let values = reset_values(doc, names, options)?;
    // Refused like `fill` (repaired documents), also with nothing to reset.
    IncrementalUpdate::new(doc)?;
    if values.is_empty() {
        return Ok(Vec::new());
    }
    update(doc, &borrowed(&values), options, true)?.write_appended()
}

fn borrowed(values: &[(String, FieldValue)]) -> Vec<(&str, FieldValue)> {
    values.iter().map(|(n, v)| (n.as_str(), v.clone())).collect()
}

/// The value a reset gives `field`: its default, compared in a normal form
/// (an empty text, no choices and `Off` are all "no value").
fn default_of(field: &FormField) -> FieldValue {
    normal(&field.default_value)
}

fn normal(value: &FieldValue) -> FieldValue {
    match value {
        FieldValue::Text(t) if t.is_empty() => FieldValue::None,
        FieldValue::Choices(c) if c.is_empty() => FieldValue::None,
        FieldValue::State(s) if s == "Off" => FieldValue::None,
        FieldValue::Signed => FieldValue::None,
        v => v.clone(),
    }
}

/// The fields to reset and their default values.
fn reset_values(
    doc: &Document<'_>,
    names: Option<&[&str]>,
    options: &FillOptions,
) -> Result<Vec<(String, FieldValue)>> {
    let fields = doc.form_fields()?;
    if let Some(names) = names {
        // Unknown names get a placeholder: `update` reports them.
        return Ok(names
            .iter()
            .map(|n| {
                let value = fields
                    .iter()
                    .find(|f| f.name == *n)
                    .map_or(FieldValue::None, default_of);
                ((*n).to_owned(), value)
            })
            .collect());
    }
    let mut seen = HashSet::new();
    let mut values = Vec::new();
    for field in &fields {
        let default = default_of(field);
        let skip = matches!(field.field_type, FieldType::PushButton | FieldType::Signature)
            || (field.flags.contains(FieldFlags::READ_ONLY) && !options.fill_read_only)
            || normal(&field.value) == default
            || seen.contains(&field.name);
        if skip || acroform::is_locked(doc, &field.name)? {
            continue;
        }
        seen.insert(field.name.clone());
        values.push((field.name.clone(), default));
    }
    Ok(values)
}

fn update<'d, 'a>(
    doc: &'d Document<'a>,
    values: &[(&str, FieldValue)],
    options: &FillOptions,
    resetting: bool,
) -> Result<IncrementalUpdate<'d, 'a>> {
    let catalog = doc.catalog()?;
    let acroform_obj = catalog.get("AcroForm").cloned();
    let acroform = acroform_obj.as_ref().and_then(|a| doc.resolve_dict(a).ok());
    let permissions = acroform::docmdp_permissions(doc)?;
    if permissions == Some(DocMdpPermissions::NoChanges) {
        return Err(Error::NotPermitted(
            "the certification signature allows no changes (DocMDP P = 1)",
        ));
    }
    // The AcroForm as this update leaves it, written once if it changes.
    let mut form = acroform.clone();
    let mut form_changed = drop_xfa(
        doc,
        &catalog,
        form.as_mut(),
        options.remove_xfa,
        permissions.is_some(),
        "XFA forms (the AcroForm has /XFA): set FillOptions::remove_xfa to fill the AcroForm fields",
    )?;
    let mut update = IncrementalUpdate::new(doc)?;
    let fields = acroform::fields(doc)?;
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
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
        jobs.extend(fill_field(doc, &mut update, field, value, options, resetting, &err)?);
    }
    if !jobs.is_empty() {
        match options.appearances {
            AppearanceMode::Generate => {
                let required = embedded_fonts_required(doc);
                appearance::generate(
                    doc,
                    &mut update,
                    acroform.as_ref(),
                    jobs,
                    options.font.as_ref(),
                    required,
                )?;
            }
            AppearanceMode::NeedAppearances => {
                if pdfa_part(doc).is_some() {
                    return Err(Error::Unsupported(
                        "/NeedAppearances in a PDF/A document (PDF/A forbids it): use AppearanceMode::Generate",
                    ));
                }
                let f = form
                    .as_mut()
                    .ok_or(Error::InvalidInput("the document has no AcroForm"))?;
                let set = f.get("NeedAppearances").and_then(|v| doc.deref(v).ok()?.as_bool());
                if set != Some(true) {
                    f.insert(key("NeedAppearances"), Object::Boolean(true));
                    form_changed = true;
                }
            }
        }
    }
    if let (true, Some(form)) = (form_changed, form) {
        write_acroform(doc, &mut update, &catalog, acroform_obj, form)?;
    }
    Ok(update)
}

/// Removes the XFA form (`/XFA`) from `form`, the AcroForm as the update
/// leaves it, if it has one; returns whether it did. Dynamic XFA forms are
/// always refused; hybrid ones need `remove` (else `refusal`) and an
/// uncertified document.
pub(super) fn drop_xfa<'a>(
    doc: &Document<'a>,
    catalog: &Dict<'a>,
    form: Option<&mut Dict<'a>>,
    remove: bool,
    certified: bool,
    refusal: &'static str,
) -> Result<bool> {
    let Some(form) = form.filter(|f| f.contains_key("XFA")) else {
        return Ok(false);
    };
    let needs_rendering = catalog.get("NeedsRendering").and_then(|v| doc.deref(v).ok()?.as_bool());
    if needs_rendering == Some(true) {
        return Err(Error::Unsupported(
            "dynamic XFA forms (the catalog's /NeedsRendering is true)",
        ));
    }
    if !remove {
        return Err(Error::Unsupported(refusal));
    }
    if certified {
        return Err(Error::NotPermitted(
            "removing the XFA form of a certified document is not an allowed change",
        ));
    }
    form.remove("XFA");
    Ok(true)
}

/// Puts `value` in the field. Returns the appearance job of text and choice
/// fields, whose widgets need a new appearance.
fn fill_field<'f, 'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &'f Field<'a>,
    value: &FieldValue,
    options: &FillOptions,
    resetting: bool,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<Option<Job<'f, 'a>>> {
    let flags = read::flags(doc, field);
    let field_type = read::field_type(field.field_type.as_deref(), flags).ok_or_else(|| err("unknown field type"))?;
    if flags.contains(FieldFlags::READ_ONLY) && !options.fill_read_only {
        return Err(err(
            "the field is read-only: set FillOptions::fill_read_only to fill it",
        ));
    }
    let id = field
        .id
        .ok_or_else(|| err("the field is a direct object (not supported)"))?;
    let mut dict = field.dict.clone();
    let shown = match field_type {
        FieldType::Text => Some(set_text(doc, field, &mut dict, flags, value, err)?),
        FieldType::CheckBox | FieldType::RadioButton => {
            set_state(doc, update, field, &mut dict, field_type, flags, value, resetting, err)?;
            None
        }
        FieldType::ComboBox | FieldType::ListBox => {
            Some(set_choices(doc, field, &mut dict, field_type, flags, value, err)?)
        }
        FieldType::PushButton => return Err(err("push buttons have no value")),
        FieldType::Signature => return Err(err("signature fields are filled by signing")),
    };
    update.set(id, Object::Dictionary(dict.clone()));
    Ok(shown.map(|shown| Job {
        field,
        id,
        dict,
        field_type,
        flags,
        shown,
    }))
}

pub(super) fn key(k: &str) -> Name<'static> {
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

pub(super) fn set_text<'a>(
    doc: &Document<'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    flags: FieldFlags,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<Shown> {
    let shown = match value {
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
            text.clone()
        }
        FieldValue::None => {
            clear(field, dict, "V", text_string(""));
            String::new()
        }
        _ => return Err(err("a text field takes FieldValue::Text")),
    };
    // The rich-text value would contradict the new plain one.
    dict.remove("RV");
    Ok(Shown::Text(shown))
}

pub(super) fn set_choices<'a>(
    doc: &Document<'a>,
    field: &Field<'a>,
    dict: &mut Dict<'a>,
    field_type: FieldType,
    flags: FieldFlags,
    value: &FieldValue,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<Shown> {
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
    Ok(match field_type {
        FieldType::ListBox => Shown::List {
            items: options.into_iter().map(|o| o.display).collect(),
            selected: indices,
        },
        // A combo box shows the selected item's text, or the typed text.
        _ => Shown::Text(match (indices.first(), exports.first()) {
            (Some(&i), _) => options[i].display.clone(),
            (None, Some(typed)) => typed.clone(),
            (None, None) => String::new(),
        }),
    })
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
    resetting: bool,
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
    // A reset turns them off like a viewer's reset-form action does.
    if target.is_none() && radio && flags.contains(FieldFlags::NO_TOGGLE_TO_OFF) && !resetting {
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
pub(super) fn update_widgets<'a>(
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

/// Writes the changed AcroForm: the AcroForm object, or the catalog when
/// the AcroForm is a direct object.
pub(super) fn write_acroform<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    catalog: &Dict<'a>,
    acroform_obj: Option<Object<'a>>,
    form: Dict<'a>,
) -> Result<()> {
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
