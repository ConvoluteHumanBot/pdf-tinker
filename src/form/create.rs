//! Adding form fields: one incremental update with the new fields, their
//! widgets and their appearances.
//!
//! The update holds the new objects and only what changes: the pages that
//! get widgets (or their `/Annots` arrays when indirect), the existing
//! fields that get kids (or their `/Kids` arrays), the AcroForm (or the
//! catalog, when the AcroForm is direct or new), the `/DR` font dictionary
//! when Helvetica is added to it and, in tagged documents, the structure
//! tree (the changed nodes of its parent tree; the catalog too when its
//! root is a direct object, which becomes indirect). The original bytes are
//! never modified.

use std::collections::{HashMap, HashSet};

use super::appearance::{self, Job, Shown};
use super::fill::{drop_xfa, key, set_choices, set_text, write_acroform};
use super::structure::Structure;
use super::{ChoiceOption, FieldFlags, FieldType, FieldValue};
use crate::acroform::{self, Field, INHERITABLE};
use crate::appearance::normalize_rotation;
use crate::appearance::pdfa::{embedded_fonts_required, pdfua_part};
use crate::appearance::truetype::TrueTypeFont;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object};
use crate::page::Page;
use crate::tagged::set_structure_tab_order;
use crate::write::{IncrementalUpdate, name, text_string};

/// The `/DR` font resource new text and choice fields name in their `/DA`.
const FONT_RESOURCE: &str = "Helv";
/// Annotation flags of new widgets (ISO 32000-1 Table 165): Print.
const WIDGET_FLAGS: i64 = 4;
/// `/SigFlags` bit 1: the document has signature fields.
const SIGNATURES_EXIST: i64 = 1;

/// A colour of a new field: its text and mark, border or background.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Color {
    /// A gray level, 0 (black) to 1 (white).
    Gray(f64),
    /// Red, green and blue, each 0 to 1.
    Rgb(f64, f64, f64),
    /// Cyan, magenta, yellow and black, each 0 to 1.
    Cmyk(f64, f64, f64, f64),
}

impl Color {
    fn components(self) -> Vec<f64> {
        match self {
            Color::Gray(g) => vec![g],
            Color::Rgb(r, g, b) => vec![r, g, b],
            Color::Cmyk(c, m, y, k) => vec![c, m, y, k],
        }
    }

    fn is_valid(self) -> bool {
        self.components().iter().all(|c| (0.0..=1.0).contains(c))
    }

    fn array(self) -> Object<'static> {
        Object::Array(self.components().into_iter().map(Object::Real).collect())
    }
}

/// The alignment of a new text field's or combo box's text (`/Q`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Alignment {
    /// Left-aligned (default).
    #[default]
    Left,
    /// Centred.
    Center,
    /// Right-aligned.
    Right,
}

/// The mark a new check box or radio button shows when it is on.
///
/// pdfrs draws the mark with paths, so the appearance needs no font. The
/// widget's `/MK /CA` names the matching ZapfDingbats character, which
/// viewers use if they draw the button themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ButtonStyle {
    /// A check mark (default for check boxes).
    Check,
    /// A filled circle (default for radio buttons).
    Circle,
    /// A cross.
    Cross,
    /// A filled square.
    Square,
    /// A filled diamond.
    Diamond,
}

impl ButtonStyle {
    /// The ZapfDingbats character for `/MK /CA`.
    fn caption(self) -> &'static str {
        match self {
            ButtonStyle::Check => "4",
            ButtonStyle::Circle => "l",
            ButtonStyle::Cross => "8",
            ButtonStyle::Square => "n",
            ButtonStyle::Diamond => "u",
        }
    }
}

/// One widget of a new field: where it is drawn.
///
/// `#[non_exhaustive]`: build it with [`NewWidget::new`] and the `with_*`
/// methods.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NewWidget {
    /// The index of the page (0-based).
    pub page: usize,
    /// The rectangle in default user space, as the page is before its
    /// `/Rotate` is applied.
    pub rect: Rect,
    /// Check boxes and radio buttons: the name of the widget's on state.
    /// Default: `Yes` for check boxes, `Choice1`, `Choice2`... (by position)
    /// for radio buttons. Not `Off`, which is the off state.
    pub on_state: Option<String>,
    /// The rotation of the widget's content, in degrees counterclockwise (a
    /// multiple of 90, `/MK /R`). Default: the page's `/Rotate`, so the
    /// content is upright as the page is displayed.
    pub rotation: Option<i32>,
}

impl NewWidget {
    /// A widget on page `page` (0-based) at `rect`.
    pub fn new(page: usize, rect: Rect) -> Self {
        NewWidget {
            page,
            rect,
            on_state: None,
            rotation: None,
        }
    }

    /// Sets the on state's name (see [`NewWidget::on_state`]).
    pub fn with_on_state(mut self, state: impl Into<String>) -> Self {
        self.on_state = Some(state.into());
        self
    }

    /// Sets the rotation of the content (see [`NewWidget::rotation`]).
    pub fn with_rotation(mut self, degrees: i32) -> Self {
        self.rotation = Some(degrees);
        self
    }
}

/// A form field to add with [`add_fields`].
///
/// `#[non_exhaustive]`: build it with a constructor ([`NewField::text`],
/// [`NewField::check_box`], [`NewField::radio_buttons`],
/// [`NewField::combo_box`], [`NewField::list_box`],
/// [`NewField::signature`]) and the `with_*` methods.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NewField {
    /// The fully qualified name. Dots separate the names of parent fields:
    /// `address.city` is the field `city` below the field `address`, which
    /// is added too unless the form has it.
    pub name: String,
    /// The field type. Push buttons are not supported.
    pub field_type: FieldType,
    /// The widgets, at least one (signature fields: exactly one).
    pub widgets: Vec<NewWidget>,
    /// The value, with the same rules as [`fill`](super::fill). Default:
    /// [`FieldValue::None`].
    pub value: FieldValue,
    /// The value a reset restores (`/DV`). Default: [`FieldValue::None`].
    pub default_value: FieldValue,
    /// The field flags. Those that set the type ([`FieldFlags::RADIO`],
    /// [`FieldFlags::COMBO`]) are added by the constructor; flags that do
    /// not apply to the type are refused. Default: none, except
    /// [`FieldFlags::NO_TOGGLE_TO_OFF`] for radio buttons.
    pub flags: FieldFlags,
    /// Combo and list boxes: the items (`/Opt`).
    pub options: Vec<ChoiceOption>,
    /// Text fields: the maximum length of the text (`/MaxLen`); required
    /// with [`FieldFlags::COMB`].
    pub max_len: Option<u32>,
    /// The name shown to users (`/TU`), also read by screen readers: PDF/UA
    /// requires one on every visible field, so visible fields without one
    /// are refused in documents that declare PDF/UA.
    pub tooltip: Option<String>,
    /// Text and choice fields: the font size in points, `0` for automatic
    /// (default).
    pub font_size: f64,
    /// The colour of the text, or of a button's mark. Default: black.
    pub text_color: Color,
    /// Text fields and combo boxes: the alignment of the text.
    pub alignment: Alignment,
    /// The border colour and width of every widget. Default: none.
    pub border: Option<(Color, f64)>,
    /// The background colour of every widget. Default: none.
    pub background: Option<Color>,
    /// Check boxes and radio buttons: the mark. Default:
    /// [`ButtonStyle::Check`] for check boxes, [`ButtonStyle::Circle`] for
    /// radio buttons.
    pub style: Option<ButtonStyle>,
}

impl NewField {
    fn new(name: impl Into<String>, field_type: FieldType, widgets: Vec<NewWidget>) -> Self {
        NewField {
            name: name.into(),
            field_type,
            widgets,
            value: FieldValue::None,
            default_value: FieldValue::None,
            flags: match field_type {
                FieldType::RadioButton => FieldFlags::NO_TOGGLE_TO_OFF,
                _ => FieldFlags::default(),
            },
            options: Vec::new(),
            max_len: None,
            tooltip: None,
            font_size: 0.0,
            text_color: Color::Gray(0.0),
            alignment: Alignment::Left,
            border: None,
            background: None,
            style: None,
        }
    }

    /// A text field with one widget on page `page` (0-based) at `rect`.
    pub fn text(name: impl Into<String>, page: usize, rect: Rect) -> Self {
        Self::new(name, FieldType::Text, vec![NewWidget::new(page, rect)])
    }

    /// A check box with one widget (on state `Yes`).
    pub fn check_box(name: impl Into<String>, page: usize, rect: Rect) -> Self {
        Self::new(name, FieldType::CheckBox, vec![NewWidget::new(page, rect)])
    }

    /// A set of radio buttons, without buttons yet: add them with
    /// [`NewField::with_button`].
    pub fn radio_buttons(name: impl Into<String>) -> Self {
        Self::new(name, FieldType::RadioButton, Vec::new())
    }

    /// A combo box with these items and one widget.
    pub fn combo_box(
        name: impl Into<String>,
        page: usize,
        rect: Rect,
        options: impl IntoIterator<Item = ChoiceOption>,
    ) -> Self {
        let mut field = Self::new(name, FieldType::ComboBox, vec![NewWidget::new(page, rect)]);
        field.options = options.into_iter().collect();
        field
    }

    /// A list box with these items and one widget.
    pub fn list_box(
        name: impl Into<String>,
        page: usize,
        rect: Rect,
        options: impl IntoIterator<Item = ChoiceOption>,
    ) -> Self {
        let mut field = Self::new(name, FieldType::ListBox, vec![NewWidget::new(page, rect)]);
        field.options = options.into_iter().collect();
        field
    }

    /// An empty signature field with one widget, for signing later (a
    /// zero-size `rect` makes it invisible).
    pub fn signature(name: impl Into<String>, page: usize, rect: Rect) -> Self {
        Self::new(name, FieldType::Signature, vec![NewWidget::new(page, rect)])
    }

    /// Adds a widget.
    pub fn with_widget(mut self, widget: NewWidget) -> Self {
        self.widgets.push(widget);
        self
    }

    /// Adds a radio button (or a check box widget) with this on state.
    pub fn with_button(self, page: usize, rect: Rect, on_state: impl Into<String>) -> Self {
        self.with_widget(NewWidget::new(page, rect).with_on_state(on_state))
    }

    /// Sets the value (see [`NewField::value`]).
    pub fn with_value(mut self, value: FieldValue) -> Self {
        self.value = value;
        self
    }

    /// Sets the default value (see [`NewField::default_value`]).
    pub fn with_default_value(mut self, value: FieldValue) -> Self {
        self.default_value = value;
        self
    }

    /// Sets the field flags, replacing the constructor's (see
    /// [`NewField::flags`]).
    pub fn with_flags(mut self, flags: FieldFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Sets the maximum length of a text field's text.
    pub fn with_max_len(mut self, max_len: u32) -> Self {
        self.max_len = Some(max_len);
        self
    }

    /// Sets the name shown to users (`/TU`).
    pub fn with_tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Sets the font size (`0` for automatic).
    pub fn with_font_size(mut self, size: f64) -> Self {
        self.font_size = size;
        self
    }

    /// Sets the colour of the text or mark.
    pub fn with_text_color(mut self, color: Color) -> Self {
        self.text_color = color;
        self
    }

    /// Sets the alignment of the text.
    pub fn with_alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Sets the border colour and width of every widget.
    pub fn with_border(mut self, color: Color, width: f64) -> Self {
        self.border = Some((color, width));
        self
    }

    /// Sets the background colour of every widget.
    pub fn with_background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    /// Sets the mark of a check box or radio button.
    pub fn with_style(mut self, style: ButtonStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Whether the field holds variable text (has a `/DA`).
    fn has_text(&self) -> bool {
        matches!(
            self.field_type,
            FieldType::Text | FieldType::ComboBox | FieldType::ListBox
        )
    }

    fn is_button(&self) -> bool {
        matches!(self.field_type, FieldType::CheckBox | FieldType::RadioButton)
    }
}

impl ChoiceOption {
    /// An item with an export value and a displayed text (they may be the
    /// same).
    pub fn new(export: impl Into<String>, display: impl Into<String>) -> Self {
        ChoiceOption {
            export: export.into(),
            display: display.into(),
        }
    }
}

/// Options for [`add_fields`].
///
/// `#[non_exhaustive]`: build it with [`AddOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct AddOptions {
    /// The font for the appearances of new text and choice fields whose
    /// value Helvetica cannot draw, and, in PDF/A and PDF/UA documents, of
    /// every new field with text, with the same rules as
    /// [`FillOptions::font`](super::FillOptions::font). Default: none.
    pub font: Option<TrueTypeFont>,
    /// Whether to remove the XFA form (`/XFA`) of a hybrid form. Default:
    /// `false`, XFA forms are refused ([`Error::Unsupported`]), as when
    /// filling (see [`FillOptions::remove_xfa`](super::FillOptions::remove_xfa)).
    pub remove_xfa: bool,
}

impl AddOptions {
    /// Sets the font for generated appearances (see [`AddOptions::font`]).
    pub fn with_font(mut self, font: TrueTypeFont) -> Self {
        self.font = Some(font);
        self
    }

    /// Sets whether the XFA form of a hybrid form is removed (see
    /// [`AddOptions::remove_xfa`]).
    pub fn with_remove_xfa(mut self, remove: bool) -> Self {
        self.remove_xfa = remove;
        self
    }
}

/// Adds form fields and returns the updated document: the original bytes
/// followed by one incremental update.
///
/// - **Names:** each new name must be new: not the name of a field the form
///   has, nor of one above or below such a field (`a` when `a.b` exists, or
///   `a.b` when `a` is a field with a value). Parent fields named by the
///   dots that the form lacks are added; an existing parent gets the new
///   field as a kid and passes on its inheritable attributes, as it does
///   to its other kids.
/// - **Widgets:** printed (`/F 4`), on the pages given, with a generated
///   appearance (`/AP`). A field with one widget is merged with it (one
///   dictionary); radio buttons and fields with several widgets have
///   widget kids. In a tagged document each widget gets a `/Form`
///   structure element (holding its object reference, at the end of the
///   document element) and its page gets `/Tabs /S` unless it has a tab
///   order.
/// - **Text and choice fields:** `/DA` names Helvetica (`/Helv`, added to
///   the AcroForm's `/DR` if missing), at [`NewField::font_size`]. The
///   appearance follows the rules of
///   [`AppearanceMode::Generate`](super::AppearanceMode::Generate): text
///   Helvetica cannot draw, and any text in a PDF/A or PDF/UA document,
///   needs [`AddOptions::font`]; text that does not fit is refused.
/// - **PDF/UA documents** (`pdfuaid:part` in the XMP metadata): every new
///   field with a visible widget needs a [tooltip](NewField::with_tooltip)
///   (ISO 14289-1 7.18.1; as veraPDF checks it, zero-size widgets, such as an
///   invisible signature field's, and parent fields added for dotted names,
///   which have none, need no tooltip). The same rule applies to new
///   signature fields made by signing (`sign::SignOptions::tooltip`).
/// - **Check boxes and radio buttons:** an on and an off appearance per
///   widget, the mark drawn with paths ([`ButtonStyle`]).
/// - **Signature fields:** empty, one widget, for signing later
///   (`sign::SignOptions::create_field` set to `false`). `/SigFlags` gets
///   SignaturesExist.
///
/// Refused ([`Error::FormField`], naming the field): push buttons, names
/// in use, values the field cannot take (checked as [`fill`](super::fill)
/// checks them), flags of another field type, rich text, comb fields without
/// `/MaxLen`, missing or empty widgets, pages that do not exist, invalid
/// colours or sizes. Refused documents: certified ones (any DocMDP level,
/// [`Error::NotPermitted`]: adding fields is not a change a certification
/// allows), fields locked by a signature (FieldMDP), XFA forms unless
/// [`AddOptions::remove_xfa`], and damaged documents that had to be
/// repaired ([`Error::InvalidInput`]).
pub fn add_fields(doc: &Document<'_>, fields: &[NewField], options: &AddOptions) -> Result<Vec<u8>> {
    update(doc, fields, options)?.write()
}

/// Like [`add_fields`], but returns only the new revision: the bytes to
/// append to the original document.
pub fn add_fields_appended(doc: &Document<'_>, fields: &[NewField], options: &AddOptions) -> Result<Vec<u8>> {
    update(doc, fields, options)?.write_appended()
}

/// A new field as built so far.
struct Built<'a> {
    /// The field as the appearance generator reads it: merged with its
    /// widget, or with its widgets as direct kids.
    field: Field<'a>,
    id: ObjId,
    field_type: FieldType,
    flags: FieldFlags,
    /// The widgets' objects (the field's own for a merged widget).
    widget_ids: Vec<ObjId>,
    /// Text and choice fields: what the appearance shows.
    shown: Option<Shown>,
    /// Check boxes and radio buttons: each widget's on state.
    states: Vec<String>,
}

impl<'a> Built<'a> {
    /// The widget dictionaries, in order.
    fn widgets_mut(&mut self) -> Vec<&mut Dict<'a>> {
        match self.field.widget_kids.is_empty() {
            true => vec![&mut self.field.dict],
            false => self
                .field
                .widget_kids
                .iter_mut()
                .filter_map(|k| match k {
                    Object::Dictionary(d) => Some(d),
                    _ => None,
                })
                .collect(),
        }
    }
}

/// The pages that get widgets.
struct Pages<'a> {
    pages: Vec<(Page<'a>, ObjId, Vec<ObjId>)>,
}

impl<'a> Pages<'a> {
    fn page(&mut self, doc: &Document<'a>, index: usize) -> Result<(ObjId, i32)> {
        if let Some((page, id, _)) = self.pages.iter().find(|(p, ..)| p.index() == index) {
            return Ok((*id, page.rotation()));
        }
        let page = doc.page(index)?;
        let id = page
            .id()
            .ok_or(Error::InvalidInput("the page is not an indirect object"))?;
        let rotation = page.rotation();
        self.pages.push((page, id, Vec::new()));
        Ok((id, rotation))
    }

    fn add(&mut self, page: ObjId, widget: ObjId) {
        if let Some((.., widgets)) = self.pages.iter_mut().find(|(_, id, _)| *id == page) {
            widgets.push(widget);
        }
    }

    /// Adds the widgets to the pages' `/Annots`, rewriting only what holds
    /// them: the annotation array object if indirect, otherwise the page
    /// dictionary. In a tagged document a page without a tab order gets
    /// `/Tabs /S` (the structure order).
    fn write(self, doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>, tagged: bool) {
        for (page, page_id, widgets) in self.pages {
            let new = widgets.iter().map(|&w| Object::Reference(w));
            let mut dict = page.dict().clone();
            let mut dict_changed = false;
            if tagged && set_structure_tab_order(&mut dict) {
                dict_changed = true;
            }
            let annots = dict.get("Annots").cloned();
            let indirect = match &annots {
                Some(Object::Reference(array_id)) => match doc.deref(&Object::Reference(*array_id)) {
                    Ok(Object::Array(items)) => Some((*array_id, items)),
                    _ => None,
                },
                _ => None,
            };
            match indirect {
                Some((array_id, mut items)) => {
                    items.extend(new);
                    update.set(array_id, Object::Array(items));
                }
                None => {
                    let mut items = match annots {
                        Some(Object::Array(items)) => items,
                        _ => Vec::new(),
                    };
                    items.extend(new);
                    dict.insert(key("Annots"), Object::Array(items));
                    dict_changed = true;
                }
            }
            if dict_changed {
                update.set(page_id, Object::Dictionary(dict));
            }
        }
    }
}

/// Where new fields go in the field tree.
#[derive(Default)]
struct Tree<'a> {
    /// Existing fields that get kids, as the update leaves them.
    nodes: HashMap<ObjId, Dict<'a>>,
    /// Existing indirect `/Kids` arrays that get kids.
    arrays: HashMap<ObjId, Vec<Object<'a>>>,
    /// New parent fields, by object.
    groups: HashMap<ObjId, Dict<'a>>,
    /// New parent fields, by fully qualified name.
    group_names: HashMap<String, ObjId>,
    /// New top-level fields, for `/Fields`.
    top: Vec<ObjId>,
}

impl<'a> Tree<'a> {
    /// Places the field `id` named `name` in the tree, adding the missing
    /// parent fields. Returns its parent (`None` at the top) and the
    /// inheritable attributes its existing ancestors pass on.
    fn place(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        top: &[Object<'a>],
        name: &str,
        id: ObjId,
        err: &dyn Fn(&'static str) -> Error,
    ) -> Result<(Option<ObjId>, Dict<'a>)> {
        let segments: Vec<&str> = name.split('.').collect();
        let mut parent: Option<ObjId> = None;
        let mut inherited = Dict::new();
        // The kids of `parent` in the document; `None` once below a new parent.
        let mut kids: Option<Vec<Object<'a>>> = Some(top.to_vec());
        for (i, segment) in segments.iter().enumerate().take(segments.len().saturating_sub(1)) {
            let prefix = segments[..=i].join(".");
            if let Some(&group) = self.group_names.get(&prefix) {
                parent = Some(group);
                kids = None;
                continue;
            }
            match kids.as_ref().and_then(|k| find_kid(doc, k, segment)) {
                Some(Object::Reference(node_id)) => {
                    let node = doc.resolve_dict(&Object::Reference(node_id))?;
                    for k in INHERITABLE {
                        if let Some(v) = node.get(k) {
                            inherited.insert(key(k), v.clone());
                        }
                    }
                    kids = Some(match node.get("Kids").map(|k| doc.deref(k)) {
                        Some(Ok(Object::Array(items))) => items,
                        _ => Vec::new(),
                    });
                    parent = Some(node_id);
                }
                Some(_) => return Err(err("a parent field is a direct object (not supported)")),
                None => {
                    let group = update.allocate();
                    let mut dict = Dict::new();
                    if let Some(p) = parent {
                        dict.insert(key("Parent"), Object::Reference(p));
                    }
                    dict.insert(key("T"), text_string(segment));
                    dict.insert(key("Kids"), Object::Array(Vec::new()));
                    self.attach(doc, parent, group)?;
                    self.groups.insert(group, dict);
                    self.group_names.insert(prefix, group);
                    parent = Some(group);
                    kids = None;
                }
            }
        }
        self.attach(doc, parent, id)?;
        Ok((parent, inherited))
    }

    /// Adds `kid` to the kids of `parent` (a new or existing field), or to
    /// the top-level fields.
    fn attach(&mut self, doc: &Document<'a>, parent: Option<ObjId>, kid: ObjId) -> Result<()> {
        let Some(parent) = parent else {
            self.top.push(kid);
            return Ok(());
        };
        if let Some(group) = self.groups.get_mut(&parent) {
            push_kid(group, kid);
            return Ok(());
        }
        let mut node = match self.nodes.remove(&parent) {
            Some(node) => node,
            None => doc.resolve_dict(&Object::Reference(parent))?,
        };
        match node.get("Kids").cloned() {
            Some(Object::Reference(array_id)) => {
                let items = match self.arrays.remove(&array_id) {
                    Some(items) => Some(items),
                    None => match doc.deref(&Object::Reference(array_id)) {
                        Ok(Object::Array(items)) => Some(items),
                        _ => None,
                    },
                };
                match items {
                    Some(mut items) => {
                        items.push(Object::Reference(kid));
                        self.arrays.insert(array_id, items);
                        // The field itself does not change.
                        return Ok(());
                    }
                    None => node.insert(key("Kids"), Object::Array(vec![Object::Reference(kid)])),
                }
            }
            _ => push_kid(&mut node, kid),
        }
        self.nodes.insert(parent, node);
        Ok(())
    }

    fn write(self, update: &mut IncrementalUpdate<'_, 'a>) {
        for (id, node) in self.nodes.into_iter().chain(self.groups) {
            update.set(id, Object::Dictionary(node));
        }
        for (id, items) in self.arrays {
            update.set(id, Object::Array(items));
        }
    }
}

fn push_kid<'a>(dict: &mut Dict<'a>, kid: ObjId) {
    let mut items = match dict.get("Kids") {
        Some(Object::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    items.push(Object::Reference(kid));
    dict.insert(key("Kids"), Object::Array(items));
}

/// The kid whose partial name (`/T`) is `segment`.
fn find_kid<'a>(doc: &Document<'a>, kids: &[Object<'a>], segment: &str) -> Option<Object<'a>> {
    kids.iter()
        .find(|kid| {
            doc.resolve_dict(kid).is_ok_and(|d| {
                d.get("T")
                    .and_then(|t| doc.deref(t).ok())
                    .and_then(|t| t.as_string().map(acroform::text))
                    .is_some_and(|t| t == *segment)
            })
        })
        .cloned()
}

/// Checks the names of the new fields against each other and the form's.
fn check_names(doc: &Document<'_>, fields: &[NewField], existing: &[String]) -> Result<()> {
    let mut seen: HashSet<&str> = HashSet::new();
    let below = |a: &str, b: &str| a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'.';
    for field in fields {
        let name = field.name.as_str();
        let err = |reason| Error::FormField {
            field: name.to_owned(),
            reason,
        };
        if name.split('.').any(str::is_empty) {
            return Err(err("empty name, or an empty part between dots"));
        }
        if !seen.insert(name) {
            return Err(err("given more than once"));
        }
        let all = existing.iter().chain(fields.iter().map(|f| &f.name));
        for other in all {
            if below(other, name) {
                return Err(err("a field below this name exists"));
            }
            if below(name, other) {
                return Err(err("a field above this name is a terminal field, not a parent"));
            }
        }
        if existing.iter().any(|e| e == name) {
            return Err(err("the form has a field with this name"));
        }
        if acroform::is_locked(doc, name)? {
            return Err(Error::NotPermitted("a field is locked by a signature (FieldMDP)"));
        }
    }
    Ok(())
}

/// Checks what does not depend on the document.
fn check_field(field: &NewField, err: &dyn Fn(&'static str) -> Error) -> Result<()> {
    let common = FieldFlags::READ_ONLY.0 | FieldFlags::REQUIRED.0 | FieldFlags::NO_EXPORT.0;
    let allowed = match field.field_type {
        FieldType::Text => {
            if field.flags.contains(FieldFlags::RICH_TEXT) {
                return Err(err("rich text fields are not supported"));
            }
            FieldFlags::MULTILINE.0
                | FieldFlags::PASSWORD.0
                | FieldFlags::FILE_SELECT.0
                | FieldFlags::DO_NOT_SPELL_CHECK.0
                | FieldFlags::DO_NOT_SCROLL.0
                | FieldFlags::COMB.0
        }
        FieldType::CheckBox | FieldType::Signature => 0,
        FieldType::RadioButton => FieldFlags::RADIO.0 | FieldFlags::NO_TOGGLE_TO_OFF.0 | FieldFlags::RADIOS_IN_UNISON.0,
        FieldType::ComboBox => {
            FieldFlags::COMBO.0
                | FieldFlags::EDIT.0
                | FieldFlags::SORT.0
                | FieldFlags::DO_NOT_SPELL_CHECK.0
                | FieldFlags::COMMIT_ON_SEL_CHANGE.0
        }
        FieldType::ListBox => FieldFlags::SORT.0 | FieldFlags::MULTI_SELECT.0 | FieldFlags::COMMIT_ON_SEL_CHANGE.0,
        FieldType::PushButton => return Err(err("push buttons are not supported")),
    };
    if field.flags.0 & !(common | allowed) != 0 {
        return Err(err("flags that do not apply to this field type"));
    }
    if field.flags.contains(FieldFlags::COMB) {
        let others = FieldFlags::MULTILINE.0 | FieldFlags::PASSWORD.0 | FieldFlags::FILE_SELECT.0;
        if field.max_len.is_none() || field.flags.0 & others != 0 {
            return Err(err(
                "a comb field needs /MaxLen and cannot be multiline, password or file select",
            ));
        }
    }
    match (field.max_len, field.field_type) {
        (Some(0), _) => return Err(err("/MaxLen must be at least 1")),
        (Some(_), t) if t != FieldType::Text => return Err(err("only text fields have /MaxLen")),
        _ => {}
    }
    if !field.options.is_empty() && !matches!(field.field_type, FieldType::ComboBox | FieldType::ListBox) {
        return Err(err("only combo and list boxes have options"));
    }
    if field.widgets.is_empty() {
        return Err(err("the field has no widgets"));
    }
    if field.field_type == FieldType::Signature && field.widgets.len() > 1 {
        return Err(err("a new signature field has one widget"));
    }
    let colours = [Some(field.text_color), field.border.map(|b| b.0), field.background];
    if colours.iter().flatten().any(|c| !c.is_valid()) {
        return Err(err("colour components must be between 0 and 1"));
    }
    if field.border.is_some_and(|(_, w)| !(w.is_finite() && w >= 0.0)) {
        return Err(err("invalid border width"));
    }
    if !(field.font_size.is_finite() && field.font_size >= 0.0) {
        return Err(err("invalid font size"));
    }
    if field.style.is_some() && !field.is_button() {
        return Err(err("only check boxes and radio buttons have a mark style"));
    }
    for widget in &field.widgets {
        let r = widget.rect;
        let (w, h) = (r.width(), r.height());
        let finite = [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite());
        let invisible = field.field_type == FieldType::Signature && w == 0.0 && h == 0.0;
        if !finite || !(invisible || (w > 0.0 && h > 0.0)) {
            return Err(err("a widget's rectangle is empty or invalid"));
        }
        if widget.rotation.is_some_and(|r| r % 90 != 0) {
            return Err(err("a widget's rotation is not a multiple of 90"));
        }
        match (&widget.on_state, field.is_button()) {
            (Some(_), false) => return Err(err("only check boxes and radio buttons have on states")),
            (Some(s), true) if s.is_empty() || s == "Off" => {
                return Err(err("an on state is empty or Off"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The on state of each widget of a new button.
fn on_states(field: &NewField, err: &dyn Fn(&'static str) -> Error) -> Result<Vec<String>> {
    let states: Vec<String> = field
        .widgets
        .iter()
        .enumerate()
        .map(|(i, w)| match (&w.on_state, field.field_type) {
            (Some(s), _) => s.clone(),
            (None, FieldType::RadioButton) => format!("Choice{}", i + 1),
            (None, _) => "Yes".to_owned(),
        })
        .collect();
    let unison = field.flags.contains(FieldFlags::RADIOS_IN_UNISON);
    if field.field_type == FieldType::RadioButton && !unison {
        let distinct: HashSet<&String> = states.iter().collect();
        if distinct.len() != states.len() {
            return Err(err(
                "radio buttons with the same on state need FieldFlags::RADIOS_IN_UNISON",
            ));
        }
    }
    Ok(states)
}

/// The state a button value selects: `None` for off.
fn button_state<'v>(
    value: &'v FieldValue,
    states: &[String],
    err: &dyn Fn(&'static str) -> Error,
) -> Result<Option<&'v str>> {
    match value {
        FieldValue::None => Ok(None),
        FieldValue::State(s) if s == "Off" => Ok(None),
        FieldValue::State(s) if states.contains(s) => Ok(Some(s)),
        FieldValue::State(_) => Err(err("not one of the widgets' on states")),
        _ => Err(err("a check box or radio button takes FieldValue::State")),
    }
}

fn state_name(state: &str) -> Object<'static> {
    Object::Name(Name::new(state.as_bytes().to_vec()))
}

fn update<'d, 'a>(
    doc: &'d Document<'a>,
    fields: &[NewField],
    options: &AddOptions,
) -> Result<IncrementalUpdate<'d, 'a>> {
    if fields.is_empty() {
        return Err(Error::InvalidInput("no fields to add"));
    }
    let catalog = doc.catalog()?;
    if acroform::docmdp_permissions(doc)?.is_some() {
        return Err(Error::NotPermitted(
            "adding fields to a certified document is not a change a certification allows",
        ));
    }
    let acroform_obj = catalog.get("AcroForm").cloned();
    let mut form = acroform_obj.as_ref().and_then(|a| doc.resolve_dict(a).ok());
    let existed = form.is_some();
    let mut form_changed = drop_xfa(
        doc,
        &catalog,
        form.as_mut(),
        options.remove_xfa,
        false,
        "XFA forms (the AcroForm has /XFA): set AddOptions::remove_xfa to add AcroForm fields",
    )?;
    let mut update = IncrementalUpdate::new(doc)?;
    let mut form = form.unwrap_or_default();
    let existing: Vec<String> = acroform::fields(doc)?.into_iter().map(|f| f.name).collect();
    check_names(doc, fields, &existing)?;
    let page_count = doc.page_count()?;
    let pdfua = pdfua_part(doc).is_some();
    for field in fields {
        let err = |reason| Error::FormField {
            field: field.name.clone(),
            reason,
        };
        check_field(field, &err)?;
        if field.widgets.iter().any(|w| w.page >= page_count) {
            return Err(err("a widget's page does not exist"));
        }
        // ISO 14289-1 7.18.1: a visible field's tooltip is its accessible name.
        let visible = field
            .widgets
            .iter()
            .any(|w| w.rect.width() != 0.0 && w.rect.height() != 0.0);
        if pdfua && visible && field.tooltip.as_deref().is_none_or(|t| t.trim().is_empty()) {
            return Err(err("PDF/UA needs a tooltip on every visible field (with_tooltip)"));
        }
    }

    // Helvetica in /DR, for the /DA of text and choice fields.
    let view = match fields.iter().any(NewField::has_text) {
        true => add_helvetica(doc, &mut update, &mut form, &mut form_changed)?,
        false => form.clone(),
    };
    let top: Vec<Object<'a>> = match form.get("Fields").map(|f| doc.deref(f)) {
        Some(Ok(Object::Array(items))) => items,
        _ => Vec::new(),
    };

    let mut tree = Tree::default();
    let mut pages = Pages { pages: Vec::new() };
    let mut structure = Structure::load(doc);
    let tagged = structure.is_some();
    let mut built: Vec<Built<'a>> = Vec::with_capacity(fields.len());
    for field in fields {
        let err = |reason| Error::FormField {
            field: field.name.clone(),
            reason,
        };
        let id = update.allocate();
        let (parent, inherited) = tree.place(doc, &mut update, &top, &field.name, id, &err)?;
        let mut b = build(doc, &mut update, field, id, parent, inherited, &mut pages, &err)?;
        if let Some(structure) = structure.as_mut() {
            let ids = b.widget_ids.clone();
            for (widget, widget_id) in b.widgets_mut().into_iter().zip(ids) {
                let Some(page_id) = widget.get("P").and_then(Object::as_reference) else {
                    continue;
                };
                if let Some(k) = structure.added(doc, &mut update, page_id, widget_id) {
                    widget.insert(key("StructParent"), Object::Integer(k));
                }
            }
        }
        built.push(b);
    }

    // Appearances.
    let required = embedded_fonts_required(doc);
    let generated: Vec<Vec<Option<ObjId>>> = {
        let jobs: Vec<Job<'_, 'a>> = built
            .iter()
            .filter_map(|b| {
                Some(Job {
                    field: &b.field,
                    id: b.id,
                    dict: b.field.dict.clone(),
                    field_type: b.field_type,
                    flags: b.flags,
                    shown: match b.shown.as_ref()? {
                        Shown::Text(t) => Shown::Text(t.clone()),
                        Shown::List { items, selected } => Shown::List {
                            items: items.clone(),
                            selected: selected.clone(),
                        },
                    },
                })
            })
            .collect();
        appearance::generate_streams(doc, &mut update, Some(&view), jobs, options.font.as_ref(), required)?
            .into_iter()
            .map(|(_, streams)| streams.into_iter().map(|s| s.map(|(id, _)| id)).collect())
            .collect()
    };
    let mut generated = generated.into_iter();
    for (b, field) in built.iter_mut().zip(fields) {
        if b.shown.is_some() {
            let streams = generated.next().unwrap_or_default();
            for (widget, stream) in b.widgets_mut().into_iter().zip(streams) {
                if let Some(stream) = stream {
                    let mut ap = Dict::new();
                    ap.insert(key("N"), Object::Reference(stream));
                    widget.insert(key("AP"), Object::Dictionary(ap));
                }
            }
            continue;
        }
        let colour = field.text_color.components();
        let style = field.style.unwrap_or(match field.field_type {
            FieldType::RadioButton => ButtonStyle::Circle,
            _ => ButtonStyle::Check,
        });
        let round = field.field_type == FieldType::RadioButton;
        let states = b.states.clone();
        for (i, widget) in b.widgets_mut().into_iter().enumerate() {
            let Some(look) = appearance::look(doc, widget) else {
                continue;
            };
            let mut ap = Dict::new();
            match field.field_type {
                FieldType::Signature => {
                    let stream = update.add(appearance::plain_appearance(&look));
                    ap.insert(key("N"), Object::Reference(stream));
                }
                _ => {
                    let Some(on) = states.get(i) else { continue };
                    let [on_stream, off_stream] = appearance::button_appearances(&look, style, &colour, round);
                    let mut states = Dict::new();
                    states.insert(
                        Name::new(on.as_bytes().to_vec()),
                        Object::Reference(update.add(on_stream)),
                    );
                    states.insert(key("Off"), Object::Reference(update.add(off_stream)));
                    ap.insert(key("N"), Object::Dictionary(states));
                }
            }
            widget.insert(key("AP"), Object::Dictionary(ap));
        }
    }

    // The new objects.
    let mut signatures = false;
    for b in built {
        signatures |= b.field_type == FieldType::Signature;
        let Field { dict, widget_kids, .. } = b.field;
        if widget_kids.is_empty() {
            update.set(b.id, Object::Dictionary(dict));
            continue;
        }
        update.set(b.id, Object::Dictionary(dict));
        for (kid, widget_id) in widget_kids.into_iter().zip(b.widget_ids) {
            if let Object::Dictionary(widget) = kid {
                update.set(widget_id, Object::Dictionary(widget));
            }
        }
    }

    // The AcroForm.
    let new_top: Vec<Object<'a>> = tree.top.iter().map(|&id| Object::Reference(id)).collect();
    if !new_top.is_empty() {
        match form.get("Fields").cloned() {
            Some(Object::Reference(array_id))
                if matches!(doc.deref(&Object::Reference(array_id)), Ok(Object::Array(_))) =>
            {
                let mut items = top.clone();
                items.extend(new_top);
                update.set(array_id, Object::Array(items));
            }
            _ => {
                let mut items = top.clone();
                items.extend(new_top);
                form.insert(key("Fields"), Object::Array(items));
                form_changed = true;
            }
        }
    }
    if signatures {
        let flags = form
            .get("SigFlags")
            .and_then(|f| doc.deref(f).ok()?.as_i64())
            .unwrap_or(0);
        if flags & SIGNATURES_EXIST == 0 {
            form.insert(key("SigFlags"), Object::Integer(flags | SIGNATURES_EXIST));
            form_changed = true;
        }
    }
    tree.write(&mut update);
    pages.write(doc, &mut update, tagged);
    match (existed, acroform_obj) {
        (true, obj) if form_changed => write_acroform(doc, &mut update, &catalog, obj, form)?,
        (true, _) => {}
        (false, _) => {
            // A new AcroForm, as an object of its own.
            let root = doc
                .trailer()
                .get("Root")
                .and_then(Object::as_reference)
                .ok_or(Error::InvalidInput("the catalog is not an indirect object"))?;
            if form.get("DA").is_none() && fields.iter().any(NewField::has_text) {
                form.insert(key("DA"), text_string(&format!("/{FONT_RESOURCE} 0 Tf 0 g")));
            }
            let form_id = update.add(Object::Dictionary(form));
            let mut catalog = catalog.clone();
            catalog.insert(key("AcroForm"), Object::Reference(form_id));
            update.set(root, Object::Dictionary(catalog));
        }
    }
    // Last: a direct structure root rewrites the catalog as left above.
    if let Some(structure) = structure {
        structure.write(&mut update);
    }
    Ok(update)
}

/// Adds `/Helv` (Helvetica, WinAnsiEncoding) to the AcroForm's `/DR` fonts
/// unless they have it, writing the `/DR` or font dictionary object when
/// indirect (else `form` changes). Returns the AcroForm as the appearance
/// generator should read it (with `/DR` and its fonts direct).
fn add_helvetica<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    form: &mut Dict<'a>,
    form_changed: &mut bool,
) -> Result<Dict<'a>> {
    let dr_obj = form.get("DR").cloned();
    let mut dr = dr_obj
        .as_ref()
        .and_then(|d| doc.resolve_dict(d).ok())
        .unwrap_or_default();
    let fonts_obj = dr.get("Font").cloned();
    let mut fonts = fonts_obj
        .as_ref()
        .and_then(|f| doc.resolve_dict(f).ok())
        .unwrap_or_default();
    let mut view = form.clone();
    if fonts.contains_key(FONT_RESOURCE) {
        let mut view_dr = dr.clone();
        view_dr.insert(key("Font"), Object::Dictionary(fonts));
        view.insert(key("DR"), Object::Dictionary(view_dr));
        return Ok(view);
    }
    let mut helvetica = Dict::new();
    helvetica.insert(key("Type"), name("Font"));
    helvetica.insert(key("Subtype"), name("Type1"));
    helvetica.insert(key("BaseFont"), name("Helvetica"));
    helvetica.insert(key("Encoding"), name("WinAnsiEncoding"));
    fonts.insert(key(FONT_RESOURCE), Object::Dictionary(helvetica));
    let mut view_dr = dr.clone();
    view_dr.insert(key("Font"), Object::Dictionary(fonts.clone()));
    view.insert(key("DR"), Object::Dictionary(view_dr));
    match (&fonts_obj, &dr_obj) {
        (Some(Object::Reference(font_id)), _) if doc.resolve_dict(&Object::Reference(*font_id)).is_ok() => {
            update.set(*font_id, Object::Dictionary(fonts));
        }
        (_, Some(Object::Reference(dr_id))) if doc.resolve_dict(&Object::Reference(*dr_id)).is_ok() => {
            dr.insert(key("Font"), Object::Dictionary(fonts));
            update.set(*dr_id, Object::Dictionary(dr));
        }
        _ => {
            dr.insert(key("Font"), Object::Dictionary(fonts));
            form.insert(key("DR"), Object::Dictionary(dr));
            *form_changed = true;
        }
    }
    Ok(view)
}

/// Builds the field `id` and its widgets.
#[allow(clippy::too_many_arguments)]
fn build<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &NewField,
    id: ObjId,
    parent: Option<ObjId>,
    inherited: Dict<'a>,
    pages: &mut Pages<'a>,
    err: &dyn Fn(&'static str) -> Error,
) -> Result<Built<'a>> {
    let partial = field.name.rsplit('.').next().unwrap_or(&field.name);
    let flags = FieldFlags(
        field.flags.0
            | match field.field_type {
                FieldType::RadioButton => FieldFlags::RADIO.0,
                FieldType::ComboBox => FieldFlags::COMBO.0,
                _ => 0,
            },
    );
    let mut dict = Dict::new();
    if let Some(parent) = parent {
        dict.insert(key("Parent"), Object::Reference(parent));
    }
    dict.insert(key("T"), text_string(partial));
    let ft = match field.field_type {
        FieldType::Text => "Tx",
        FieldType::ComboBox | FieldType::ListBox => "Ch",
        FieldType::Signature => "Sig",
        _ => "Btn",
    };
    dict.insert(key("FT"), name(ft));
    if flags.0 != 0 || inherited.contains_key("Ff") {
        dict.insert(key("Ff"), Object::Integer(i64::from(flags.0)));
    }
    if let Some(tooltip) = &field.tooltip {
        dict.insert(key("TU"), text_string(tooltip));
    }
    if field.has_text() {
        let da = format!(
            "/{FONT_RESOURCE} {} Tf {}",
            appearance::num(field.font_size),
            appearance::colour_op(&field.text_color.components(), false)
        );
        dict.insert(key("DA"), text_string(&da));
        let q = match field.alignment {
            Alignment::Left => 0,
            Alignment::Center => 1,
            Alignment::Right => 2,
        };
        if q != 0 || inherited.contains_key("Q") {
            dict.insert(key("Q"), Object::Integer(q));
        }
    }
    if let Some(max_len) = field.max_len {
        dict.insert(key("MaxLen"), Object::Integer(i64::from(max_len)));
    }
    if !field.options.is_empty() {
        let items = field
            .options
            .iter()
            .map(|o| match o.export == o.display {
                true => text_string(&o.export),
                false => Object::Array(vec![text_string(&o.export), text_string(&o.display)]),
            })
            .collect();
        dict.insert(key("Opt"), Object::Array(items));
    }

    // Values.
    let probe = |dict: &Dict<'a>| Field {
        name: field.name.clone(),
        id: Some(id),
        field_type: Some(ft.as_bytes().to_vec()),
        dict: dict.clone(),
        inherited: inherited.clone(),
        widget_kids: Vec::new(),
    };
    let mut shown = None;
    let mut button = None;
    match field.field_type {
        FieldType::Text | FieldType::ComboBox | FieldType::ListBox => {
            let set = |dict: &mut Dict<'a>, value: &FieldValue| match field.field_type {
                FieldType::Text => set_text(doc, &probe(dict), dict, flags, value, err),
                _ => set_choices(doc, &probe(dict), dict, field.field_type, flags, value, err),
            };
            if field.default_value != FieldValue::None {
                let mut scratch = dict.clone();
                set(&mut scratch, &field.default_value)?;
                if let Some(dv) = scratch.get("V").cloned() {
                    dict.insert(key("DV"), dv);
                }
            }
            shown = Some(set(&mut dict, &field.value)?);
        }
        FieldType::CheckBox | FieldType::RadioButton => {
            let states = on_states(field, err)?;
            let on = button_state(&field.value, &states, err)?;
            if let Some(dv) = button_state(&field.default_value, &states, err)? {
                dict.insert(key("DV"), state_name(dv));
            }
            dict.insert(key("V"), state_name(on.unwrap_or("Off")));
            button = Some((states, on.map(str::to_owned)));
        }
        FieldType::Signature => {
            if field.value != FieldValue::None || field.default_value != FieldValue::None {
                return Err(err("a new signature field has no value: sign it"));
            }
        }
        FieldType::PushButton => return Err(err("push buttons are not supported")),
    }

    // Widgets.
    let merged = field.widgets.len() == 1 && field.field_type != FieldType::RadioButton;
    let mut widget_ids = Vec::with_capacity(field.widgets.len());
    let mut kids = Vec::with_capacity(field.widgets.len());
    let mut first_on = true;
    for (i, w) in field.widgets.iter().enumerate() {
        let (page_id, page_rotation) = pages.page(doc, w.page)?;
        let widget_id = if merged { id } else { update.allocate() };
        pages.add(page_id, widget_id);
        let r = w.rect;
        let mut widget = Dict::new();
        widget.insert(key("Type"), name("Annot"));
        widget.insert(key("Subtype"), name("Widget"));
        widget.insert(
            key("Rect"),
            Object::Array(
                [r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1)]
                    .map(Object::Real)
                    .to_vec(),
            ),
        );
        widget.insert(key("F"), Object::Integer(WIDGET_FLAGS));
        widget.insert(key("P"), Object::Reference(page_id));
        let rotation = w.rotation.map_or(page_rotation, |r| normalize_rotation(i64::from(r)));
        let mut mk = Dict::new();
        if rotation != 0 {
            mk.insert(key("R"), Object::Integer(i64::from(rotation)));
        }
        if let Some((colour, _)) = field.border {
            mk.insert(key("BC"), colour.array());
        }
        if let Some(colour) = field.background {
            mk.insert(key("BG"), colour.array());
        }
        if field.is_button() {
            let style = field.style.unwrap_or(match field.field_type {
                FieldType::RadioButton => ButtonStyle::Circle,
                _ => ButtonStyle::Check,
            });
            mk.insert(key("CA"), text_string(style.caption()));
        }
        if !mk.is_empty() {
            widget.insert(key("MK"), Object::Dictionary(mk));
        }
        if let Some((_, width)) = field.border {
            let mut bs = Dict::new();
            bs.insert(key("W"), Object::Real(width));
            bs.insert(key("S"), name("S"));
            widget.insert(key("BS"), Object::Dictionary(bs));
        }
        if let Some((states, on)) = &button {
            let state = &states[i];
            // Radio buttons without RadiosInUnison: only the first widget
            // with the state turns on.
            let unison = field.field_type == FieldType::CheckBox || flags.contains(FieldFlags::RADIOS_IN_UNISON);
            let is_on = on.as_deref() == Some(state.as_str()) && (unison || first_on);
            if is_on {
                first_on = false;
            }
            widget.insert(key("AS"), state_name(if is_on { state } else { "Off" }));
        }
        if merged {
            for (k, v) in widget.iter() {
                dict.insert(k.clone(), v.clone());
            }
        } else {
            widget.insert(key("Parent"), Object::Reference(id));
            kids.push(Object::Dictionary(widget));
        }
        widget_ids.push(widget_id);
    }
    if !merged {
        dict.insert(
            key("Kids"),
            Object::Array(widget_ids.iter().map(|&w| Object::Reference(w)).collect()),
        );
    }
    let field_type_name = Some(ft.as_bytes().to_vec());
    Ok(Built {
        field: Field {
            name: field.name.clone(),
            id: Some(id),
            field_type: field_type_name,
            dict,
            inherited,
            widget_kids: kids,
        },
        id,
        field_type: field.field_type,
        flags,
        widget_ids,
        shown,
        states: button.map(|(states, _)| states).unwrap_or_default(),
    })
}
