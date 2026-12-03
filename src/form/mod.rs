//! Interactive forms (AcroForm): reading fields ([`Document::form_fields`]),
//! filling them ([`fill`]), resetting them to their defaults ([`reset`]),
//! adding new ones ([`add_fields`]), flattening them into the page content
//! ([`flatten`], [`flatten_all_except`]) and removing them ([`remove`]).
//!
//! A separate strategy, like text extraction and signing: parsing a
//! [`Document`] never reads the form, and the functions here read only the
//! AcroForm field tree, the field and widget dictionaries and, to place
//! widgets on pages, the page tree.
//!
//! Values are read as stored in the document. pdfrs never runs the form's
//! JavaScript: calculated fields (`/CO`) are not recomputed and formatting
//! actions (`/AA`) are not applied. XFA form data is not read; a hybrid
//! form's XFA part can be removed when filling ([`FillOptions::remove_xfa`]).

mod appearance;
mod create;
mod fill;
mod flatten;
mod read;
mod structure;

pub use crate::appearance::truetype::TrueTypeFont;
pub use create::{AddOptions, Alignment, ButtonStyle, Color, NewField, NewWidget, add_fields, add_fields_appended};
pub use fill::{AppearanceMode, FillOptions, fill, fill_appended, reset, reset_appended};
pub use flatten::{
    FlattenOptions, flatten, flatten_all_except, flatten_all_except_appended, flatten_appended, remove, remove_appended,
};

use crate::document::Document;
use crate::error::Result;
use crate::geom::Rect;

/// The type of a form field (`/FT`, and for buttons and choices the field
/// flags; ISO 32000-1 12.7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldType {
    /// A text field (`/FT /Tx`).
    Text,
    /// A check box (`/FT /Btn`, neither radio nor push button).
    CheckBox,
    /// A set of radio buttons (`/FT /Btn` with [`FieldFlags::RADIO`]).
    RadioButton,
    /// A push button (`/FT /Btn` with [`FieldFlags::PUSHBUTTON`]); it has
    /// no value.
    PushButton,
    /// A combo box (`/FT /Ch` with [`FieldFlags::COMBO`]).
    ComboBox,
    /// A list box (`/FT /Ch` without [`FieldFlags::COMBO`]).
    ListBox,
    /// A signature field (`/FT /Sig`). With the `sign` feature,
    /// `Document::signatures` describes its signature.
    Signature,
}

/// The value of a form field (`/V`) or its default (`/DV`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldValue {
    /// No value.
    None,
    /// The text of a text field.
    Text(String),
    /// The state of a check box or radio button: the name of the
    /// appearance state of the widget that is on (see
    /// [`FieldWidget::on_state`]), or `Off`.
    ///
    /// When the field has [`FormField::options`] (PDF 1.4 export values),
    /// state names are often indices into them (`0`, `1`...).
    State(String),
    /// The selected items of a combo box or list box (one, or several with
    /// [`FieldFlags::MULTI_SELECT`]): their export values, or the typed
    /// text of an editable combo box.
    Choices(Vec<String>),
    /// A signature field holding a signature.
    Signed,
}

/// Field flags (`/Ff`, ISO 32000-1 Tables 221, 226, 228 and 230). The
/// meaning of a bit depends on the field type; some bits have one name per
/// type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FieldFlags(u32);

impl FieldFlags {
    /// The user may not change the value.
    pub const READ_ONLY: FieldFlags = FieldFlags(1 << 0);
    /// The field must have a value when the form is submitted.
    pub const REQUIRED: FieldFlags = FieldFlags(1 << 1);
    /// The field is not exported when the form is submitted.
    pub const NO_EXPORT: FieldFlags = FieldFlags(1 << 2);
    /// Text: several lines.
    pub const MULTILINE: FieldFlags = FieldFlags(1 << 12);
    /// Text: a password, not echoed or stored.
    pub const PASSWORD: FieldFlags = FieldFlags(1 << 13);
    /// Radio buttons: one button is always on.
    pub const NO_TOGGLE_TO_OFF: FieldFlags = FieldFlags(1 << 14);
    /// Button: radio buttons.
    pub const RADIO: FieldFlags = FieldFlags(1 << 15);
    /// Button: a push button.
    pub const PUSHBUTTON: FieldFlags = FieldFlags(1 << 16);
    /// Choice: a combo box (otherwise a list box).
    pub const COMBO: FieldFlags = FieldFlags(1 << 17);
    /// Combo box: the user may type a value not in the list.
    pub const EDIT: FieldFlags = FieldFlags(1 << 18);
    /// Choice: the options are sorted (for authoring tools).
    pub const SORT: FieldFlags = FieldFlags(1 << 19);
    /// Text: the value is a file path.
    pub const FILE_SELECT: FieldFlags = FieldFlags(1 << 20);
    /// List box: several items may be selected.
    pub const MULTI_SELECT: FieldFlags = FieldFlags(1 << 21);
    /// Text and choice: no spell checking.
    pub const DO_NOT_SPELL_CHECK: FieldFlags = FieldFlags(1 << 22);
    /// Text: no scrolling beyond the field's size.
    pub const DO_NOT_SCROLL: FieldFlags = FieldFlags(1 << 23);
    /// Text: one character per cell, `/MaxLen` cells (comb).
    pub const COMB: FieldFlags = FieldFlags(1 << 24);
    /// Text: the value is rich text (`/RV`).
    pub const RICH_TEXT: FieldFlags = FieldFlags(1 << 25);
    /// Radio buttons: buttons with the same on state turn on together.
    pub const RADIOS_IN_UNISON: FieldFlags = FieldFlags(1 << 25);
    /// Choice: the value is committed as soon as a selection is made.
    pub const COMMIT_ON_SEL_CHANGE: FieldFlags = FieldFlags(1 << 26);

    /// The raw `/Ff` value.
    pub fn bits(self) -> u32 {
        self.0
    }

    /// Whether every flag set in `other` is set.
    pub fn contains(self, other: FieldFlags) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for FieldFlags {
    type Output = FieldFlags;

    /// The flags set in either.
    fn bitor(self, other: FieldFlags) -> FieldFlags {
        FieldFlags(self.0 | other.0)
    }
}

impl std::ops::BitOrAssign for FieldFlags {
    fn bitor_assign(&mut self, other: FieldFlags) {
        self.0 |= other.0;
    }
}

/// An item of a combo box or list box (`/Opt`), or the export value of a
/// check box or radio button widget.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChoiceOption {
    /// The value stored in `/V` when the item is selected.
    pub export: String,
    /// The text shown to the user (the export value if the item has no
    /// separate text).
    pub display: String,
}

/// A widget annotation of a field: where it is drawn.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FieldWidget {
    /// Index of the page the widget is on (from `/P`, or else the page
    /// whose `/Annots` lists it); `None` if neither finds it.
    pub page: Option<usize>,
    /// The widget's rectangle in default user space (`/Rect`), if valid.
    pub rect: Option<Rect>,
    /// For check boxes and radio buttons: the name of the widget's on
    /// state (the appearance state in `/AP /N` other than `Off`).
    pub on_state: Option<String>,
    /// The current appearance state (`/AS`), if any.
    pub state: Option<String>,
}

/// A terminal form field: one value, shown by one or more widgets.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FormField {
    /// Fully qualified name (`parent.child`).
    pub name: String,
    /// The name shown to users (`/TU`), if any.
    pub alternate_name: Option<String>,
    /// The field type.
    pub field_type: FieldType,
    /// The field flags.
    pub flags: FieldFlags,
    /// The current value (`/V`, possibly inherited).
    pub value: FieldValue,
    /// The value a reset restores (`/DV`, possibly inherited).
    pub default_value: FieldValue,
    /// Combo and list boxes: the items (`/Opt`). Check boxes and radio
    /// buttons: the export values of their widgets, in order (`/Opt`, PDF
    /// 1.4), if any. Otherwise empty.
    pub options: Vec<ChoiceOption>,
    /// Text fields: the maximum length of the text (`/MaxLen`), if any.
    pub max_len: Option<u32>,
    /// The field's widgets, in order.
    pub widgets: Vec<FieldWidget>,
}

impl Document<'_> {
    /// Lists the terminal fields of the interactive form (AcroForm), in the
    /// order of the field tree, with their values as stored. Empty when the
    /// document has no form.
    ///
    /// Reads only the field tree, the field and widget dictionaries and,
    /// when a widget lacks `/P`, the pages' `/Annots`. Fields whose type is
    /// missing or unknown are skipped. Values are not computed: see the
    /// [module documentation](crate::form).
    pub fn form_fields(&self) -> Result<Vec<FormField>> {
        read::form_fields(self)
    }
}
