//! Reading the fields of an AcroForm: types, values, options, flags and
//! widgets.

use std::collections::HashMap;

use super::{ChoiceOption, FieldFlags, FieldType, FieldValue, FieldWidget, FormField};
use crate::acroform::{self, Field, text};
use crate::document::Document;
use crate::error::Result;
use crate::geom::Rect;
use crate::object::{Dict, ObjId, Object};

pub(crate) fn form_fields(doc: &Document<'_>) -> Result<Vec<FormField>> {
    let mut pages = PageIndex::default();
    let mut out = Vec::new();
    for field in acroform::fields(doc)? {
        let flags = flags(doc, &field);
        let Some(field_type) = field_type(field.field_type.as_deref(), flags) else {
            continue;
        };
        let value = match field_type {
            FieldType::PushButton => FieldValue::None,
            _ => value(doc, field.get("V"), field_type),
        };
        let default_value = match field_type {
            FieldType::PushButton | FieldType::Signature => FieldValue::None,
            _ => value_of(doc, field.get("DV"), field_type),
        };
        let options = match field_type {
            FieldType::Text | FieldType::PushButton | FieldType::Signature => Vec::new(),
            _ => options(doc, &field.dict),
        };
        let max_len = match field_type {
            FieldType::Text => field
                .get("MaxLen")
                .and_then(|m| doc.deref(m).ok()?.as_i64())
                .and_then(|m| u32::try_from(m).ok()),
            _ => None,
        };
        let buttons = matches!(field_type, FieldType::CheckBox | FieldType::RadioButton);
        let widgets = widgets(doc, &field)
            .into_iter()
            .map(|(id, dict)| widget(doc, &mut pages, id, &dict, buttons))
            .collect();
        out.push(FormField {
            alternate_name: string(doc, field.dict.get("TU")),
            name: field.name,
            field_type,
            flags,
            value,
            default_value,
            options,
            max_len,
            widgets,
        });
    }
    Ok(out)
}

pub(super) fn flags<'a>(doc: &Document<'a>, field: &Field<'a>) -> FieldFlags {
    let bits = field.get("Ff").and_then(|f| doc.deref(f).ok()?.as_i64()).unwrap_or(0);
    // Only the low 32 bits are defined (ISO 32000-1 12.7.3.1).
    FieldFlags((bits & 0xFFFF_FFFF) as u32)
}

pub(super) fn field_type(ft: Option<&[u8]>, flags: FieldFlags) -> Option<FieldType> {
    Some(match ft? {
        b"Tx" => FieldType::Text,
        b"Btn" if flags.contains(FieldFlags::PUSHBUTTON) => FieldType::PushButton,
        b"Btn" if flags.contains(FieldFlags::RADIO) => FieldType::RadioButton,
        b"Btn" => FieldType::CheckBox,
        b"Ch" if flags.contains(FieldFlags::COMBO) => FieldType::ComboBox,
        b"Ch" => FieldType::ListBox,
        b"Sig" => FieldType::Signature,
        _ => return None,
    })
}

/// `/V`: for a signature field, whether it holds a signature.
pub(super) fn value<'a>(doc: &Document<'a>, v: Option<&Object<'a>>, field_type: FieldType) -> FieldValue {
    match field_type {
        FieldType::Signature => match v.map(|v| doc.deref(v)) {
            Some(Ok(Object::Dictionary(_))) => FieldValue::Signed,
            _ => FieldValue::None,
        },
        _ => value_of(doc, v, field_type),
    }
}

/// A value of a text, button or choice field, read leniently: names and
/// strings are accepted wherever either is expected.
fn value_of<'a>(doc: &Document<'a>, v: Option<&Object<'a>>, field_type: FieldType) -> FieldValue {
    let Some(Ok(v)) = v.map(|v| doc.deref(v)) else {
        return FieldValue::None;
    };
    match field_type {
        FieldType::Text => match v {
            // A text stream (ISO 32000-1 Table 228).
            Object::Stream(s) => doc
                .decode_stream(&s)
                .map_or(FieldValue::None, |bytes| FieldValue::Text(text(&bytes))),
            v => name_or_string(&v).map_or(FieldValue::None, FieldValue::Text),
        },
        FieldType::CheckBox | FieldType::RadioButton => name_or_string(&v).map_or(FieldValue::None, FieldValue::State),
        FieldType::ComboBox | FieldType::ListBox => match v {
            Object::Array(items) => FieldValue::Choices(
                items
                    .iter()
                    .filter_map(|i| name_or_string(&doc.deref(i).ok()?))
                    .collect(),
            ),
            v => name_or_string(&v).map_or(FieldValue::None, |s| FieldValue::Choices(vec![s])),
        },
        FieldType::PushButton | FieldType::Signature => FieldValue::None,
    }
}

fn name_or_string(v: &Object<'_>) -> Option<String> {
    match v {
        Object::Name(n) => Some(String::from_utf8_lossy(n.as_bytes()).into_owned()),
        Object::String(s) => Some(s.to_text_lossy()),
        _ => None,
    }
}

fn string<'a>(doc: &Document<'a>, v: Option<&Object<'a>>) -> Option<String> {
    doc.deref(v?).ok()?.as_string().map(text)
}

/// `/Opt` (not inheritable): items that are a text string, or an array of
/// export value and text.
pub(super) fn options<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Vec<ChoiceOption> {
    let Some(Ok(Object::Array(items))) = field.get("Opt").map(|o| doc.deref(o)) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match doc.deref(item).ok()? {
            Object::Array(pair) => {
                let export = string(doc, pair.first())?;
                let display = string(doc, pair.get(1)).unwrap_or_else(|| export.clone());
                Some(ChoiceOption { export, display })
            }
            item => {
                let export = item.as_string().map(text)?;
                Some(ChoiceOption {
                    display: export.clone(),
                    export,
                })
            }
        })
        .collect()
}

/// The field's widget dictionaries: its kids without `/T`, or the field
/// itself when it has none (field and widget merged).
pub(super) fn widgets<'a>(doc: &Document<'a>, field: &Field<'a>) -> Vec<(Option<ObjId>, Dict<'a>)> {
    if field.widget_kids.is_empty() {
        return vec![(field.id, field.dict.clone())];
    }
    field
        .widget_kids
        .iter()
        .filter_map(|kid| Some((kid.as_reference(), doc.resolve_dict(kid).ok()?)))
        .collect()
}

fn widget<'a>(
    doc: &Document<'a>,
    pages: &mut PageIndex,
    id: Option<ObjId>,
    dict: &Dict<'a>,
    buttons: bool,
) -> FieldWidget {
    let on_state = match buttons {
        true => on_state(doc, dict),
        false => None,
    };
    FieldWidget {
        page: pages.page_of(doc, dict, id),
        rect: rect(doc, dict),
        on_state,
        state: dict
            .get("AS")
            .and_then(|s| doc.deref(s).ok())
            .and_then(|s| name_or_string(&s)),
    }
}

/// The name of a button widget's on state: the first key of `/AP /N` (or
/// else `/AP /D`) other than `Off`.
fn on_state<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<String> {
    on_state_name(doc, widget).map(|name| String::from_utf8_lossy(&name).into_owned())
}

/// [`on_state`] as the name's bytes, to write it back exactly.
pub(super) fn on_state_name<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<Vec<u8>> {
    let ap = doc.resolve_dict(widget.get("AP")?).ok()?;
    ["N", "D"].into_iter().find_map(|key| {
        let states = doc.resolve_dict(ap.get(key)?).ok()?;
        states
            .iter()
            .map(|(name, _)| name.as_bytes())
            .find(|name| *name != b"Off")
            .map(<[u8]>::to_vec)
    })
}

pub(super) fn rect<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<Rect> {
    let Ok(Object::Array(r)) = doc.deref(widget.get("Rect")?) else {
        return None;
    };
    let n: Vec<f64> = r.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
    let [x0, y0, x1, y1] = n[..] else { return None };
    n.iter().all(|v| v.is_finite()).then(|| Rect::new(x0, y0, x1, y1))
}

/// Page numbers of widgets, built on first use: page objects by id (for
/// `/P`), and, only when a widget has no usable `/P`, the annotations each
/// page lists.
#[derive(Default)]
struct PageIndex {
    pages: Option<HashMap<ObjId, usize>>,
    annots: Option<HashMap<ObjId, usize>>,
}

impl PageIndex {
    fn page_of<'a>(&mut self, doc: &Document<'a>, widget: &Dict<'a>, id: Option<ObjId>) -> Option<usize> {
        if let Some(p) = widget.get("P").and_then(Object::as_reference) {
            let pages = self.pages.get_or_insert_with(|| {
                doc.pages()
                    .flatten()
                    .filter_map(|page| Some((page.id()?, page.index())))
                    .collect()
            });
            if let Some(&index) = pages.get(&p) {
                return Some(index);
            }
        }
        let annots = self.annots.get_or_insert_with(|| {
            let mut annots = HashMap::new();
            for page in doc.pages().flatten() {
                if let Some(Ok(Object::Array(items))) = page.dict().get("Annots").map(|a| doc.deref(a)) {
                    for item in items {
                        if let Some(annot) = item.as_reference() {
                            annots.entry(annot).or_insert(page.index());
                        }
                    }
                }
            }
            annots
        });
        annots.get(&id?).copied()
    }
}
