//! Appearance streams for filled text and choice fields (variable text,
//! ISO 32000-1 12.7.3.3).
//!
//! Each widget gets a form XObject drawing its background and border
//! (`/MK /BG`, `/MK /BC`, `/BS`), then the text inside `/Tx BMC ... EMC`,
//! clipped to the widget. The font is the field's `/DA` font when it can
//! draw the text, else the caller's TrueType font. Text that does not fit is
//! refused, never cut, as for visible signatures (list boxes scroll).

use super::{ButtonStyle, FieldFlags, FieldType, read};
use crate::acroform::Field;
use crate::appearance::embed::{EmbeddedFont, embed_font};
use crate::appearance::pdfa::Conformance;
use crate::appearance::text::{self, Glyph, HELVETICA_METRICS, LEADING, Metrics, block_height, wrap};
use crate::appearance::truetype::TrueTypeFont;
use crate::appearance::{key, normalize_rotation};
use crate::content::operations;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, ObjId, Object, PdfString, Stream};
use crate::write::{IncrementalUpdate, name, write_object};

/// Automatic font size of multiline text fields and list boxes: the
/// largest that fits, at most this.
const MAX_AUTO_MULTILINE: f64 = 12.0;
/// Smallest automatic font size; text that does not fit even at this size
/// is refused.
const MIN_AUTO: f64 = 4.0;
/// Height of a single text line relative to its glyph extent.
const LINE_ROOM: f64 = 1.15;
/// Courier ascender and descender (AFM), in em.
const COURIER_METRICS: Metrics = Metrics {
    ascent: 0.629,
    descent: 0.157,
};
/// The selection colour of list boxes.
const HIGHLIGHT: &str = "0.6 0.75686 0.8549 rg";

/// What a filled text or choice field shows.
pub(super) enum Shown {
    /// Text fields and combo boxes: one text.
    Text(String),
    /// List boxes: every item's text and the selected indices.
    List { items: Vec<String>, selected: Vec<usize> },
}

impl Shown {
    fn chars(&self) -> String {
        match self {
            Shown::Text(t) => t.clone(),
            Shown::List { items, .. } => items.concat(),
        }
    }
}

/// A filled field whose widgets need a new appearance.
pub(super) struct Job<'f, 'a> {
    pub(super) field: &'f Field<'a>,
    pub(super) id: ObjId,
    /// The field dictionary as filling wrote it (with the new value).
    pub(super) dict: Dict<'a>,
    pub(super) field_type: FieldType,
    pub(super) flags: FieldFlags,
    pub(super) shown: Shown,
}

/// The default appearance string (`/DA`): font, size (0 = automatic) and
/// text colour.
#[derive(Debug, Clone, PartialEq)]
struct Da {
    font: Option<Vec<u8>>,
    size: f64,
    color: String,
}

fn parse_da(da: &[u8]) -> Da {
    let mut out = Da {
        font: None,
        size: 0.0,
        color: "0 g".to_owned(),
    };
    for op in operations(da) {
        let numbers: Vec<f64> = op.operands.iter().filter_map(Object::as_f64).collect();
        match (op.operator, &op.operands[..]) {
            (b"Tf", [Object::Name(font), size]) => {
                out.font = Some(font.as_bytes().to_vec());
                out.size = size.as_f64().filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0);
            }
            (b"g", [_]) | (b"rg", [_, _, _]) | (b"k", [_, _, _, _]) if numbers.len() == op.operands.len() => {
                let operator = std::str::from_utf8(op.operator).unwrap_or("g");
                out.color = format!("{} {operator}", join(&numbers));
            }
            _ => {}
        }
    }
    out
}

/// A number for a content stream: at most four decimals, no trailing zeros.
pub(super) fn num(v: f64) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

fn join(values: &[f64]) -> String {
    values.iter().map(|&v| num(v)).collect::<Vec<_>>().join(" ")
}

/// Advance widths of a single-byte font, in 1/1000 em.
enum Widths {
    Helvetica,
    Fixed(f64),
    Table { first: i64, widths: Vec<f64>, missing: f64 },
}

impl Widths {
    fn of(&self, code: u8) -> f64 {
        match self {
            Widths::Helvetica => text::width(code),
            Widths::Fixed(w) => *w,
            Widths::Table { first, widths, missing } => usize::try_from(i64::from(code) - first)
                .ok()
                .and_then(|i| widths.get(i).copied())
                .unwrap_or(*missing),
        }
    }
}

/// The font an appearance draws with.
enum FieldFont<'a> {
    /// A simple font with WinAnsiEncoding: the field's own font, or a
    /// standard font written for the appearance.
    WinAnsi {
        resource: Object<'a>,
        name: Vec<u8>,
        widths: Widths,
        metrics: Metrics,
        /// Whether the font program is in the document (PDF/A requires it).
        embedded: bool,
    },
    /// The caller's TrueType font, embedded once for all fields.
    Embedded,
}

impl FieldFont<'_> {
    fn glyph(&self, c: char, embedded: Option<&EmbeddedFont>) -> Option<Glyph> {
        let c = if c == '\t' { ' ' } else { c };
        match self {
            FieldFont::WinAnsi { widths, .. } => {
                let code = text::win_ansi(c)?;
                Some(Glyph {
                    code: u16::from(code),
                    width: widths.of(code),
                    space: code == b' ',
                })
            }
            FieldFont::Embedded => embedded?.glyphs.get(&c).copied(),
        }
    }

    fn covers(&self, text: &str) -> bool {
        match self {
            FieldFont::WinAnsi { .. } => text
                .chars()
                .filter(|c| !matches!(c, '\n' | '\r'))
                .all(|c| self.glyph(c, None).is_some()),
            FieldFont::Embedded => true,
        }
    }
}

/// A standard font named by `/DA` or `/BaseFont`, for which pdfrs has the
/// metrics: Helvetica and the Courier family (fixed width). Written as a
/// direct WinAnsiEncoding font.
fn standard_font<'a>(name: &[u8], resource_name: &[u8]) -> Option<FieldFont<'a>> {
    let (base, widths, metrics) = match name {
        b"Helvetica" | b"Helv" => ("Helvetica", Widths::Helvetica, HELVETICA_METRICS),
        b"Courier" | b"Cour" => ("Courier", Widths::Fixed(600.0), COURIER_METRICS),
        b"Courier-Bold" | b"CoBo" => ("Courier-Bold", Widths::Fixed(600.0), COURIER_METRICS),
        b"Courier-Oblique" | b"CoOb" => ("Courier-Oblique", Widths::Fixed(600.0), COURIER_METRICS),
        b"Courier-BoldOblique" | b"CoBO" => ("Courier-BoldOblique", Widths::Fixed(600.0), COURIER_METRICS),
        _ => return None,
    };
    let mut font = Dict::new();
    font.insert(key("Type"), name_obj("Font"));
    font.insert(key("Subtype"), name_obj("Type1"));
    font.insert(key("BaseFont"), name_obj(base));
    font.insert(key("Encoding"), name_obj("WinAnsiEncoding"));
    Some(FieldFont::WinAnsi {
        resource: Object::Dictionary(font),
        name: resource_name.to_vec(),
        widths,
        metrics,
        embedded: false,
    })
}

fn name_obj(n: &str) -> Object<'static> {
    name(n)
}

/// The `/DA` font `font_name` from the AcroForm's `/DR`, if pdfrs can draw
/// with it: a simple font with WinAnsiEncoding and `/Widths` that is not a
/// subset (a subset may lack the glyphs of the new text) is used as is; a
/// non-embedded standard font it has metrics for (or a missing entry whose
/// name is one) is written as a standard font.
fn field_font<'a>(doc: &Document<'a>, dr_fonts: Option<&Dict<'a>>, font_name: &[u8]) -> Option<FieldFont<'a>> {
    let Some(obj) = dr_fonts.and_then(|f| f.get_bytes(font_name)) else {
        return standard_font(font_name, font_name);
    };
    let dict = doc.resolve_dict(obj).ok()?;
    if !matches!(dict.get_name("Subtype"), Some(b"Type1" | b"TrueType" | b"MMType1")) {
        return None;
    }
    let base = dict.get_name("BaseFont")?.to_vec();
    let descriptor = dict.get("FontDescriptor").and_then(|d| doc.resolve_dict(d).ok());
    let embedded = descriptor
        .as_ref()
        .is_some_and(|d| ["FontFile", "FontFile2", "FontFile3"].iter().any(|k| d.contains_key(k)));
    let subset = base.len() > 7 && base[6] == b'+' && base[..6].iter().all(u8::is_ascii_uppercase);
    let win_ansi = dict
        .get("Encoding")
        .and_then(|e| doc.deref(e).ok())
        .is_some_and(|e| e.as_name() == Some(&b"WinAnsiEncoding"[..]));
    let number = |o: &Object<'a>| doc.deref(o).ok().and_then(|v| v.as_f64());
    let widths: Option<Vec<f64>> = match dict.get("Widths").map(|w| doc.deref(w)) {
        Some(Ok(Object::Array(items))) => Some(items.iter().map(|w| number(w).unwrap_or(0.0)).collect()),
        _ => None,
    };
    let first = dict.get("FirstChar").and_then(|f| doc.deref(f).ok()?.as_i64());
    if let (true, false, Some(widths), Some(first)) = (win_ansi, subset, widths, first) {
        let metric = |k: &str| descriptor.as_ref().and_then(|d| number(d.get(k)?));
        let metrics = match (metric("Ascent"), metric("Descent")) {
            (Some(a), Some(d)) if a > 0.0 && a.is_finite() && d.is_finite() => Metrics {
                ascent: a / 1000.0,
                descent: -d.min(0.0) / 1000.0,
            },
            _ => HELVETICA_METRICS,
        };
        return Some(FieldFont::WinAnsi {
            resource: obj.clone(),
            name: font_name.to_vec(),
            widths: Widths::Table {
                first,
                widths,
                missing: metric("MissingWidth").unwrap_or(0.0),
            },
            metrics,
            embedded,
        });
    }
    if embedded {
        return None;
    }
    standard_font(&base, font_name)
}

/// A widget's box and decoration.
pub(super) struct Look {
    /// The box as displayed (width and height swapped for 90/270).
    w: f64,
    h: f64,
    rotation: i32,
    background: Option<Vec<f64>>,
    /// Colour, width and style (`S`, `D`, `U`...) of the border.
    border: Option<(Vec<f64>, f64, Vec<u8>)>,
}

pub(super) fn look<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<Look> {
    let Ok(Object::Array(r)) = doc.deref(widget.get("Rect")?) else {
        return None;
    };
    let n: Vec<f64> = r.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
    let [x0, y0, x1, y1] = n[..] else { return None };
    let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let mk = widget
        .get("MK")
        .and_then(|m| doc.resolve_dict(m).ok())
        .unwrap_or_default();
    let colour = |k: &str| -> Option<Vec<f64>> {
        let Ok(Object::Array(items)) = doc.deref(mk.get(k)?) else {
            return None;
        };
        let c: Vec<f64> = items.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
        matches!(c.len(), 1 | 3 | 4).then_some(c)
    };
    let rotation = mk
        .get("R")
        .and_then(|r| doc.deref(r).ok()?.as_i64())
        .map_or(0, normalize_rotation);
    let bs = widget.get("BS").and_then(|b| doc.resolve_dict(b).ok());
    let border_width = bs
        .as_ref()
        .and_then(|b| doc.deref(b.get("W")?).ok()?.as_f64())
        .unwrap_or(1.0)
        .clamp(0.0, w.min(h) / 2.0);
    let style = bs
        .as_ref()
        .and_then(|b| b.get_name("S").map(<[u8]>::to_vec))
        .unwrap_or_else(|| b"S".to_vec());
    let border = colour("BC")
        .filter(|_| border_width > 0.0)
        .map(|c| (c, border_width, style));
    let (w, h) = if matches!(rotation, 90 | 270) { (h, w) } else { (w, h) };
    Some(Look {
        w,
        h,
        rotation,
        background: colour("BG"),
        border,
    })
}

pub(super) fn colour_op(c: &[f64], stroke: bool) -> String {
    let op = match (c.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (_, false) => "k",
        (_, true) => "K",
    };
    format!("{} {op}", join(c))
}

/// Lines of glyphs placed at (x, baseline).
struct Placed {
    size: f64,
    runs: Vec<(f64, f64, Vec<Glyph>)>,
    highlights: Vec<[f64; 4]>,
}

/// The text area: the widget box inside the border (at least 1 point).
#[derive(Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn line_width(glyphs: &[Glyph]) -> f64 {
    glyphs.iter().map(|g| g.width).sum()
}

/// The x of a line `width` wide (points) for quadding `q`.
fn align(area: Area, pad: f64, width: f64, q: i64) -> f64 {
    match q {
        1 => area.x + (area.w - width) / 2.0,
        2 => area.x + area.w - pad - width,
        _ => area.x + pad,
    }
}

/// Baseline that centres one line of `size` vertically in a band.
fn centred_baseline(bottom: f64, height: f64, size: f64, m: Metrics) -> f64 {
    bottom + (height - (m.ascent + m.descent) * size) / 2.0 + m.descent * size
}

/// Rounding slack when checking that text fits.
const FIT_EPSILON: f64 = 1e-6;

/// Whether one line `width` wide (1/1000 em) fits a `room` x `height` box
/// at `size`; an automatic size must also be at least [`MIN_AUTO`].
fn line_fits(width: f64, size: f64, auto: bool, room: f64, height: f64, m: Metrics) -> bool {
    !(auto && size < MIN_AUTO)
        && width * size / 1000.0 <= room + FIT_EPSILON
        && (m.ascent + m.descent) * size <= height + FIT_EPSILON
}

/// One line; `None` if non-empty text does not fit (like visible
/// signatures: never cut).
fn single_line(glyphs: Vec<Glyph>, m: Metrics, fixed: f64, area: Area, pad: f64, q: i64) -> Option<Placed> {
    let text_w = line_width(&glyphs);
    let room = area.w - 2.0 * pad;
    let by_height = area.h / ((m.ascent + m.descent) * LINE_ROOM);
    let size = if fixed > 0.0 {
        fixed
    } else if text_w > 0.0 {
        by_height.min(room * 1000.0 / text_w)
    } else {
        by_height
    };
    if !glyphs.is_empty() && !line_fits(text_w, size, fixed <= 0.0, room, area.h, m) {
        return None;
    }
    let x = align(area, pad, text_w * size / 1000.0, q);
    let y = centred_baseline(area.y, area.h, size, m);
    Some(Placed {
        size,
        runs: vec![(x, y, glyphs)],
        highlights: Vec::new(),
    })
}

/// One character per cell; `None` if a character does not fit its cell.
fn comb(glyphs: Vec<Glyph>, cells: usize, m: Metrics, fixed: f64, area: Area) -> Option<Placed> {
    let cell = area.w / cells as f64;
    let widest = glyphs.iter().map(|g| g.width).fold(0.0, f64::max);
    let by_height = area.h / ((m.ascent + m.descent) * LINE_ROOM);
    let size = match (fixed > 0.0, widest > 0.0) {
        (true, _) => fixed,
        (false, true) => by_height.min(cell * 1000.0 / widest),
        (false, false) => by_height,
    };
    if !glyphs.is_empty() && !line_fits(widest, size, fixed <= 0.0, cell, area.h, m) {
        return None;
    }
    let y = centred_baseline(area.y, area.h, size, m);
    let runs = glyphs
        .into_iter()
        .enumerate()
        .map(|(i, g)| {
            let x = area.x + i as f64 * cell + (cell - g.width * size / 1000.0) / 2.0;
            (x, y, vec![g])
        })
        .collect();
    Some(Placed {
        size,
        runs,
        highlights: Vec::new(),
    })
}

/// Word-wrapped lines from the top; `None` if non-empty text does not fit
/// (like visible signatures: never cut).
fn multiline(
    paragraphs: Vec<Vec<Glyph>>,
    space: Glyph,
    m: Metrics,
    fixed: f64,
    area: Area,
    pad: f64,
    q: i64,
) -> Option<Placed> {
    let room = area.w - 2.0 * pad;
    let empty = paragraphs.iter().all(Vec::is_empty);
    let fits = |size: f64, breakable: f64| {
        let lines = wrap(&paragraphs, space, room * 1000.0 / size, breakable)?;
        (empty || block_height(size, lines.len(), m) <= area.h - pad + FIT_EPSILON).then_some(lines)
    };
    let (size, lines) = if fixed > 0.0 {
        (fixed, fits(fixed, 0.0)?)
    } else {
        // The largest size (in steps of 0.25, down to the smallest) at which
        // the wrapped text fits, breaking only words wider than a line at the
        // smallest size.
        let breakable = room * 1000.0 / MIN_AUTO;
        let steps = ((MAX_AUTO_MULTILINE - MIN_AUTO) / 0.25) as u32;
        (0..=steps)
            .map(|i| MAX_AUTO_MULTILINE - f64::from(i) * 0.25)
            .find_map(|size| Some((size, fits(size, breakable)?)))?
    };
    let top = area.y + area.h - pad / 2.0 - m.ascent * size;
    let runs = lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let x = align(area, pad, line_width(&line) * size / 1000.0, q);
            (x, top - i as f64 * size * LEADING, line)
        })
        .collect();
    Some(Placed {
        size,
        runs,
        highlights: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn list(
    items: Vec<Vec<Glyph>>,
    selected: &[usize],
    top_index: usize,
    m: Metrics,
    fixed: f64,
    area: Area,
    pad: f64,
    q: i64,
) -> Placed {
    let size = if fixed > 0.0 { fixed } else { MAX_AUTO_MULTILINE };
    let line = size * LEADING;
    let mut runs = Vec::new();
    let mut highlights = Vec::new();
    for (row, (i, item)) in items.into_iter().enumerate().skip(top_index).enumerate() {
        let top = area.y + area.h - row as f64 * line;
        if top <= area.y {
            break;
        }
        if selected.contains(&i) {
            highlights.push([area.x, top - line, area.w, line]);
        }
        let x = align(area, pad, line_width(&item) * size / 1000.0, q);
        runs.push((x, centred_baseline(top - line, line, size, m), item));
    }
    Placed { size, runs, highlights }
}

/// Writes the appearance of every widget of each job's field: one stream
/// per widget, set as its `/AP /N`. The caller's font is embedded once,
/// for all fields that need it.
pub(super) fn generate<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    acroform: Option<&Dict<'a>>,
    jobs: Vec<Job<'_, 'a>>,
    caller_font: Option<&TrueTypeFont>,
    required: Option<Conformance>,
) -> Result<()> {
    for (job, streams) in generate_streams(doc, update, acroform, jobs, caller_font, required)? {
        let mut dict = job.dict;
        super::fill::update_widgets(doc, update, job.field, &mut dict, |i, widget| {
            let Some(Some((id, _))) = streams.get(i) else {
                return false;
            };
            let mut ap = Dict::new();
            ap.insert(key("N"), Object::Reference(*id));
            widget.insert(key("AP"), Object::Dictionary(ap));
            true
        });
        update.set(job.id, Object::Dictionary(dict));
    }
    Ok(())
}

/// A generated appearance stream: its object and its dictionary.
pub(super) type Generated<'a> = (ObjId, Dict<'a>);

/// Writes the appearance stream of every widget of each job's field, and
/// returns them per job, in the order of [`read::widgets`] (`None` for a
/// widget without a usable `/Rect`). The widgets are not changed.
pub(super) fn generate_streams<'f, 'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    acroform: Option<&Dict<'a>>,
    jobs: Vec<Job<'f, 'a>>,
    caller_font: Option<&TrueTypeFont>,
    required: Option<Conformance>,
) -> Result<Vec<(Job<'f, 'a>, Vec<Option<Generated<'a>>>)>> {
    let dr_fonts = acroform
        .and_then(|a| a.get("DR"))
        .and_then(|d| doc.resolve_dict(d).ok())
        .and_then(|dr| dr.get("Font").and_then(|f| doc.resolve_dict(f).ok()));
    let string = |o: Option<&Object<'a>>| -> Option<Vec<u8>> { doc.deref(o?).ok()?.as_string().map(<[u8]>::to_vec) };
    let form_da = string(acroform.and_then(|a| a.get("DA")));
    let form_q = acroform.and_then(|a| doc.deref(a.get("Q")?).ok()?.as_i64());

    // The font of each field; the caller's font for the text the field's
    // own font cannot draw.
    let mut planned = Vec::with_capacity(jobs.len());
    let mut caller_text = String::new();
    for job in jobs {
        let da = parse_da(
            &string(job.field.get("DA"))
                .or_else(|| form_da.clone())
                .unwrap_or_default(),
        );
        let text = shown_text(&job);
        let own = da
            .font
            .as_ref()
            .and_then(|n| field_font(doc, dr_fonts.as_ref(), n))
            .filter(|f| f.covers(&text));
        // With a caller font, or in a PDF/A or PDF/UA document, nothing is
        // drawn with a font that is not embedded (ISO 19005-2 6.2.11.4.1,
        // ISO 14289-1 7.21.4.1).
        let embedded_only = caller_font.is_some() || required.is_some();
        let not_embedded = own
            .as_ref()
            .is_some_and(|f| !matches!(f, FieldFont::WinAnsi { embedded: true, .. }));
        let font = match (own, caller_font) {
            (Some(font), _) if !(embedded_only && not_embedded) => font,
            // No text: no font is needed (none is written; Helvetica's
            // metrics only feed the layout).
            _ if text.is_empty() => {
                standard_font(b"Helvetica", b"Helv").ok_or(Error::InvalidInput("no font metrics"))?
            }
            (_, Some(_)) => {
                caller_text.push_str(&text);
                FieldFont::Embedded
            }
            (own, None) => {
                return Err(Error::FormField {
                    field: job.field.name.clone(),
                    reason: match (own, required) {
                        (Some(_), Some(Conformance::PdfUa)) => {
                            "PDF/UA needs embedded fonts and the field's font is not: set a font (with_font)"
                        }
                        (Some(_), _) => {
                            "PDF/A needs embedded fonts and the field's font is not: set a font (with_font)"
                        }
                        (None, _) => "the field's font cannot draw this text: set a font (with_font)",
                    },
                });
            }
        };
        let q = job
            .field
            .get("Q")
            .and_then(|q| doc.deref(q).ok()?.as_i64())
            .or(form_q)
            .unwrap_or(0);
        planned.push((job, da, font, q));
    }
    let embedded = match (caller_text.is_empty(), caller_font) {
        (false, Some(font)) => Some(embed_font(update, font, &caller_text)?),
        _ => None,
    };

    let mut out = Vec::with_capacity(planned.len());
    for (job, da, font, q) in planned {
        let widgets = read::widgets(doc, job.field);
        let mut streams = Vec::with_capacity(widgets.len());
        for (_, widget) in &widgets {
            let stream = match look(doc, widget) {
                Some(look) => {
                    let stream = stream(doc, &job, &da, &font, embedded.as_ref(), &look, q)?;
                    let stream = keep_box(doc, widget, stream);
                    let dict = match &stream {
                        Object::Stream(s) => s.dict.clone(),
                        _ => Dict::new(),
                    };
                    Some((update.add(stream), dict))
                }
                None => None,
            };
            streams.push(stream);
        }
        out.push((job, streams));
    }
    Ok(out)
}

/// The text the field shows, with password characters masked.
fn shown_text(job: &Job<'_, '_>) -> String {
    let text = job.shown.chars();
    match job.field_type == FieldType::Text && job.flags.contains(FieldFlags::PASSWORD) {
        true => text
            .chars()
            .map(|c| if matches!(c, '\n' | '\r') { c } else { '*' })
            .collect(),
        false => text,
    }
}

fn stream<'a>(
    doc: &Document<'a>,
    job: &Job<'_, 'a>,
    da: &Da,
    font: &FieldFont<'a>,
    embedded: Option<&EmbeddedFont>,
    look: &Look,
    q: i64,
) -> Result<Object<'a>> {
    let (w, h) = (look.w, look.h);
    let glyphs = |s: &str| -> Result<Vec<Glyph>> {
        s.chars()
            .map(|c| font.glyph(c, embedded).ok_or(Error::MissingGlyph(c)))
            .collect()
    };
    let (metrics, space) = match font {
        FieldFont::WinAnsi { metrics, .. } => (*metrics, font.glyph(' ', None)),
        FieldFont::Embedded => (
            embedded.map_or(HELVETICA_METRICS, |e| e.metrics),
            font.glyph(' ', embedded),
        ),
    };
    let space = space.unwrap_or(Glyph {
        code: 32,
        width: 0.0,
        space: true,
    });
    let inset = look.border.as_ref().map_or(1.0, |(_, bw, _)| bw.max(1.0));
    let area = Area {
        x: inset,
        y: inset,
        w: (w - 2.0 * inset).max(0.0),
        h: (h - 2.0 * inset).max(0.0),
    };
    let pad = 1.0;
    let max_len = job
        .field
        .get("MaxLen")
        .and_then(|m| doc.deref(m).ok()?.as_i64())
        .and_then(|m| usize::try_from(m).ok())
        .filter(|&m| m > 0);
    let shown = shown_text(job);
    let placed = match (&job.shown, job.field_type) {
        (Shown::List { items, selected }, _) => {
            let items = items.iter().map(|i| glyphs(i)).collect::<Result<Vec<_>>>()?;
            let top_index = job
                .field
                .dict
                .get("TI")
                .and_then(|t| doc.deref(t).ok()?.as_i64())
                .and_then(|t| usize::try_from(t).ok())
                .unwrap_or(0);
            Some(list(items, selected, top_index, metrics, da.size, area, pad, q))
        }
        (_, FieldType::Text) if job.flags.contains(FieldFlags::COMB) && max_len.is_some() => {
            let cells = max_len.unwrap_or(1);
            comb(glyphs(&shown)?, cells, metrics, da.size, area)
        }
        (_, FieldType::Text) if job.flags.contains(FieldFlags::MULTILINE) => {
            let paragraphs = shown
                .split('\n')
                .map(|l| glyphs(l.strip_suffix('\r').unwrap_or(l)))
                .collect::<Result<Vec<_>>>()?;
            multiline(paragraphs, space, metrics, da.size, area, pad, q)
        }
        _ => single_line(glyphs(&shown)?, metrics, da.size, area, pad, q),
    }
    .ok_or_else(|| Error::FormField {
        field: job.field.name.clone(),
        reason: "the text does not fit in the field",
    })?;

    let mut content = decoration(look);
    content.push_str(&format!(
        "/Tx BMC\nq\n{} {} {} {} re W n\n",
        num(area.x),
        num(area.y),
        num(area.w),
        num(area.h)
    ));
    for [x, y, hw, hh] in &placed.highlights {
        content.push_str(&format!(
            "{HIGHLIGHT} {} {} {} {} re f\n",
            num(*x),
            num(*y),
            num(*hw),
            num(*hh)
        ));
    }
    let (font_name, resource): (Vec<u8>, Object<'a>) = match font {
        FieldFont::WinAnsi { resource, name, .. } => (name.clone(), resource.clone()),
        FieldFont::Embedded => (
            b"PdfrsF0".to_vec(),
            Object::Reference(
                embedded
                    .ok_or(Error::InvalidInput("the caller's font was not embedded"))?
                    .id,
            ),
        ),
    };
    let two_byte = matches!(font, FieldFont::Embedded);
    let mut bytes = content.into_bytes();
    let drawn_text = placed.runs.iter().any(|(_, _, line)| !line.is_empty());
    if drawn_text {
        bytes.extend_from_slice(b"BT\n");
        write_object(&mut bytes, &Object::Name(crate::object::Name::new(font_name.clone())));
        bytes.extend_from_slice(format!(" {} Tf\n{}\n", num(placed.size), da.color).as_bytes());
        for (x, y, line) in &placed.runs {
            if line.is_empty() {
                continue;
            }
            let codes: Vec<u8> = match two_byte {
                true => line.iter().flat_map(|g| g.code.to_be_bytes()).collect(),
                false => line.iter().map(|g| g.code as u8).collect(),
            };
            bytes.extend_from_slice(format!("1 0 0 1 {} {} Tm ", num(*x), num(*y)).as_bytes());
            write_object(&mut bytes, &Object::String(PdfString::new(codes)));
            bytes.extend_from_slice(b" Tj\n");
        }
        bytes.extend_from_slice(b"ET\n");
    }
    bytes.extend_from_slice(b"Q\nEMC\n");

    let mut resources = Dict::new();
    if drawn_text {
        let mut fonts = Dict::new();
        fonts.insert(crate::object::Name::new(font_name), resource);
        resources.insert(key("Font"), Object::Dictionary(fonts));
    }
    Ok(form_xobject(look, resources, bytes))
}

/// The background and border of a widget (`/MK /BG`, `/MK /BC`, `/BS`).
pub(super) fn decoration(look: &Look) -> String {
    let (w, h) = (look.w, look.h);
    let mut content = String::new();
    if let Some(bg) = &look.background {
        content.push_str(&format!("{} 0 0 {} {} re f\n", colour_op(bg, false), num(w), num(h)));
    }
    if let Some((bc, bw, style)) = &look.border {
        content.push_str(&format!("{} {} w\n", colour_op(bc, true), num(*bw)));
        let half = bw / 2.0;
        match &style[..] {
            b"U" => content.push_str(&format!("0 {} m {} {} l S\n", num(half), num(w), num(half))),
            b"D" => content.push_str(&format!(
                "[3] 0 d {} {} {} {} re S [] 0 d\n",
                num(half),
                num(half),
                num(w - bw),
                num(h - bw)
            )),
            _ => content.push_str(&format!(
                "{} {} {} {} re S\n",
                num(half),
                num(half),
                num(w - bw),
                num(h - bw)
            )),
        }
    }
    content
}

/// A circle path (four Bézier curves) around (`cx`, `cy`).
fn circle(cx: f64, cy: f64, r: f64) -> String {
    let k = 0.5523 * r;
    let p = |x: f64, y: f64| format!("{} {}", num(x), num(y));
    format!(
        "{} m\n{} {} {} c\n{} {} {} c\n{} {} {} c\n{} {} {} c\nh\n",
        p(cx + r, cy),
        p(cx + r, cy + k),
        p(cx + k, cy + r),
        p(cx, cy + r),
        p(cx - k, cy + r),
        p(cx - r, cy + k),
        p(cx - r, cy),
        p(cx - r, cy - k),
        p(cx - k, cy - r),
        p(cx, cy - r),
        p(cx + k, cy - r),
        p(cx + r, cy - k),
        p(cx + r, cy)
    )
}

/// The on and off appearances of a new check box or radio button widget:
/// the background and border (round for radio buttons), and, when on, the
/// mark in `colour`, drawn as paths so that no font is needed.
pub(super) fn button_appearances<'a>(look: &Look, style: ButtonStyle, colour: &[f64], round: bool) -> [Object<'a>; 2] {
    let (w, h) = (look.w, look.h);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let side = w.min(h);
    let mut off = String::new();
    if round {
        let bw = look.border.as_ref().map_or(0.0, |(_, bw, _)| *bw);
        let r = side / 2.0 - bw / 2.0;
        if let Some(bg) = &look.background {
            off.push_str(&format!("{}\n{}f\n", colour_op(bg, false), circle(cx, cy, side / 2.0)));
        }
        if let Some((bc, bw, _)) = &look.border {
            off.push_str(&format!(
                "{} {} w\n{}S\n",
                colour_op(bc, true),
                num(*bw),
                circle(cx, cy, r)
            ));
        }
    } else {
        off = decoration(look);
    }
    // The mark fills the middle 60% of the largest centred square.
    let m = side * 0.6;
    let fill = colour_op(colour, false);
    let stroke = colour_op(colour, true);
    let line = num(m * 0.12);
    let p = |x: f64, y: f64| format!("{} {}", num(cx + x * m), num(cy + y * m));
    let mark = match style {
        ButtonStyle::Check => format!(
            "{stroke} {line} w 1 J 1 j\n{} m {} l {} l S\n",
            p(-0.4, 0.0),
            p(-0.12, -0.32),
            p(0.42, 0.34)
        ),
        ButtonStyle::Cross => format!(
            "{stroke} {line} w 1 J\n{} m {} l S\n{} m {} l S\n",
            p(-0.36, -0.36),
            p(0.36, 0.36),
            p(-0.36, 0.36),
            p(0.36, -0.36)
        ),
        ButtonStyle::Circle => format!("{fill}\n{}f\n", circle(cx, cy, m * 0.3)),
        ButtonStyle::Square => format!(
            "{fill}\n{} {} {} {} re f\n",
            num(cx - m * 0.3),
            num(cy - m * 0.3),
            num(m * 0.6),
            num(m * 0.6)
        ),
        ButtonStyle::Diamond => format!(
            "{fill}\n{} m {} l {} l {} l h f\n",
            p(0.0, 0.4),
            p(0.4, 0.0),
            p(0.0, -0.4),
            p(-0.4, 0.0)
        ),
    };
    let on = format!("{off}q\n{mark}Q\n");
    [on, off].map(|content| form_xobject(look, Dict::new(), content.into_bytes()))
}

/// The appearance of a new signature field's widget: its background and
/// border only.
pub(super) fn plain_appearance<'a>(look: &Look) -> Object<'a> {
    form_xobject(look, Dict::new(), decoration(look).into_bytes())
}

/// The appearance stream of a widget: a form XObject over its box, turned
/// for its `/MK /R`.
pub(super) fn form_xobject<'a>(look: &Look, resources: Dict<'a>, bytes: Vec<u8>) -> Object<'a> {
    let (w, h) = (look.w, look.h);
    let mut dict = Dict::new();
    dict.insert(key("Type"), name("XObject"));
    dict.insert(key("Subtype"), name("Form"));
    dict.insert(key("BBox"), Object::Array([0.0, 0.0, w, h].map(Object::Real).to_vec()));
    // Turns the upright drawing so that the widget's /MK /R puts it back
    // upright (ISO 32000-1 12.5.5: BBox, transformed by Matrix, is fitted
    // to the widget's /Rect).
    let matrix = match look.rotation {
        90 => Some([0.0, 1.0, -1.0, 0.0, h, 0.0]),
        180 => Some([-1.0, 0.0, 0.0, -1.0, w, h]),
        270 => Some([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        _ => None,
    };
    if let Some(m) = matrix {
        dict.insert(key("Matrix"), Object::Array(m.map(Object::Real).to_vec()));
    }
    dict.insert(key("Resources"), Object::Dictionary(resources));
    Object::Stream(Stream::new(dict, bytes))
}

/// Largest difference between two box sizes still read as the same box, in
/// points.
const SAME_SIZE: f64 = 0.01;

/// Keeps the box of the widget's current appearance when the new one has
/// the same size and orientation: the new stream takes the old `/BBox` and
/// `/Matrix` (its drawing moved into the box when the box does not start
/// where the new one does), so that the widget's box stays as it was and
/// only the drawing changes. Where an appearance goes depends only on the
/// size of its box and the linear part of its matrix (ISO 32000-1 12.5.5),
/// so the result shows the same as the new stream would.
pub(super) fn keep_box<'a>(doc: &Document<'a>, widget: &Dict<'a>, new: Object<'a>) -> Object<'a> {
    let Object::Stream(mut new) = new else {
        return new;
    };
    let Some((_, old)) = normal_appearance(doc, widget) else {
        return Object::Stream(new);
    };
    let (Some(old_box), Some(new_box)) = (
        numbers::<4>(doc, &old.dict, "BBox"),
        numbers::<4>(doc, &new.dict, "BBox"),
    ) else {
        return Object::Stream(new);
    };
    // A matrix that is there but unreadable is not kept.
    let linear = |d: &Dict<'a>| match d.get("Matrix") {
        None => Some([1.0, 0.0, 0.0, 1.0]),
        Some(_) => numbers::<6>(doc, d, "Matrix").map(|m| [m[0], m[1], m[2], m[3]]),
    };
    let size = |b: [f64; 4]| ((b[2] - b[0]).abs(), (b[3] - b[1]).abs());
    let ((ow, oh), (nw, nh)) = (size(old_box), size(new_box));
    let same_matrix = match (linear(&old.dict), linear(&new.dict)) {
        (Some(o), Some(n)) => o.iter().zip(n).all(|(a, b)| (a - b).abs() <= 1e-6),
        _ => false,
    };
    if !(same_matrix && (ow - nw).abs() <= SAME_SIZE && (oh - nh).abs() <= SAME_SIZE) {
        return Object::Stream(new);
    }
    let corner = |b: [f64; 4]| (b[0].min(b[2]), b[1].min(b[3]));
    let ((ox, oy), (nx, ny)) = (corner(old_box), corner(new_box));
    let (dx, dy) = (ox - nx, oy - ny);
    if let Some(bbox) = old.dict.get("BBox") {
        new.dict.insert(key("BBox"), bbox.clone());
    }
    match old.dict.get("Matrix") {
        Some(matrix) => new.dict.insert(key("Matrix"), matrix.clone()),
        None => {
            new.dict.remove("Matrix");
        }
    }
    if dx != 0.0 || dy != 0.0 {
        let mut data = format!("q 1 0 0 1 {} {} cm\n", num(dx), num(dy)).into_bytes();
        data.extend_from_slice(&new.data);
        if !data.ends_with(b"\n") {
            data.push(b'\n');
        }
        data.extend_from_slice(b"Q\n");
        new = Stream::new(new.dict, data);
    }
    Object::Stream(new)
}
/// The widget's normal appearance stream (`/AP /N`, or the state `/AS`
/// selects among several) and its object.
pub(super) fn normal_appearance<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<(ObjId, Stream<'a>)> {
    let ap = doc.resolve_dict(widget.get("AP")?).ok()?;
    // A stream is always indirect; several states are a dictionary of them.
    let states = match ap.get("N")? {
        Object::Reference(id) => match doc.resolve(*id).ok()? {
            Object::Stream(stream) => return Some((*id, stream)),
            Object::Dictionary(states) => states,
            _ => return None,
        },
        Object::Dictionary(states) => states.clone(),
        _ => return None,
    };
    let state = doc.deref(widget.get("AS")?).ok()?;
    let state = state.as_name()?;
    let (_, value) = states.iter().find(|(k, _)| k.as_bytes() == state)?;
    let id = value.as_reference()?;
    match doc.resolve(id).ok()? {
        Object::Stream(stream) => Some((id, stream)),
        _ => None,
    }
}

/// Numbers of an array entry of `dict`, if it has exactly `N` finite ones.
pub(super) fn numbers<'a, const N: usize>(doc: &Document<'a>, dict: &Dict<'a>, k: &str) -> Option<[f64; N]> {
    let Ok(Object::Array(items)) = doc.deref(dict.get(k)?) else {
        return None;
    };
    let values: Vec<f64> = items.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
    let values: [f64; N] = values.try_into().ok()?;
    values.iter().all(|v| v.is_finite()).then_some(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_appearance_strings() {
        let da = parse_da(b"/Helv 0 Tf 0 g");
        assert_eq!(
            (da.font.as_deref(), da.size, da.color.as_str()),
            (Some(&b"Helv"[..]), 0.0, "0 g")
        );
        let da = parse_da(b"0.2 0.4 0.6 rg /F4 10.5 Tf");
        assert_eq!(
            (da.font.as_deref(), da.size, da.color.as_str()),
            (Some(&b"F4"[..]), 10.5, "0.2 0.4 0.6 rg")
        );
        // Damaged or empty: defaults.
        let da = parse_da(b"/X Tf 1 2 rg");
        assert_eq!((da.font, da.size, da.color.as_str()), (None, 0.0, "0 g"));
        assert_eq!(parse_da(b"/F -3 Tf").size, 0.0);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            [num(1.0), num(0.5), num(1.23456), num(-0.00001), num(f64::NAN)],
            ["1", "0.5", "1.2346", "0", "0"]
        );
    }

    fn glyphs(s: &str) -> Vec<Glyph> {
        s.chars()
            .map(|c| {
                let code = text::win_ansi(c).unwrap();
                Glyph {
                    code: u16::from(code),
                    width: text::width(code),
                    space: c == ' ',
                }
            })
            .collect()
    }

    const AREA: Area = Area {
        x: 1.0,
        y: 1.0,
        w: 198.0,
        h: 18.0,
    };

    #[test]
    fn single_line_sizes_and_alignment() {
        let m = HELVETICA_METRICS;
        // Fixed size: as given; automatic: limited by the height...
        assert_eq!(single_line(glyphs("Hi"), m, 10.0, AREA, 1.0, 0).unwrap().size, 10.0);
        let auto = single_line(glyphs("Hi"), m, 0.0, AREA, 1.0, 0).unwrap();
        assert!((auto.size - 18.0 / (0.925 * LINE_ROOM)).abs() < 1e-9, "{}", auto.size);
        // ... and by the width, down to 4 points; below that it is refused.
        let long = single_line(glyphs(&"W".repeat(40)), m, 0.0, AREA, 1.0, 0).unwrap();
        assert!((4.0..auto.size).contains(&long.size), "{}", long.size);
        assert!(single_line(glyphs(&"W".repeat(400)), m, 0.0, AREA, 1.0, 0).is_none());
        // A fixed size too wide or too tall is refused; empty text always fits.
        assert!(single_line(glyphs(&"W".repeat(40)), m, 10.0, AREA, 1.0, 0).is_none());
        assert!(single_line(glyphs("Hi"), m, 20.0, AREA, 1.0, 0).is_none());
        assert!(single_line(Vec::new(), m, 20.0, AREA, 1.0, 0).is_some());
        // Quadding.
        let x = |q| single_line(glyphs("Hi"), m, 10.0, AREA, 1.0, q).unwrap().runs[0].0;
        let width = (722.0 + 222.0) * 10.0 / 1000.0;
        assert_eq!(
            [x(0), x(1), x(2)],
            [2.0, 1.0 + (198.0 - width) / 2.0, 1.0 + 198.0 - 1.0 - width]
        );
    }

    #[test]
    fn multiline_wraps_and_shrinks() {
        let m = HELVETICA_METRICS;
        let area = Area {
            x: 1.0,
            y: 1.0,
            w: 98.0,
            h: 58.0,
        };
        let space = glyphs(" ")[0];
        let p = multiline(
            vec![glyphs("one two three four five six seven")],
            space,
            m,
            0.0,
            area,
            1.0,
            0,
        )
        .unwrap();
        assert!(p.size <= MAX_AUTO_MULTILINE && p.size >= MIN_AUTO, "{}", p.size);
        assert!(p.runs.len() > 1);
        for (_, _, line) in &p.runs {
            assert!(line_width(line) * p.size / 1000.0 <= 96.0 + 1e-9);
        }
        // Baselines go down by the leading, starting below the top.
        assert!(p.runs[0].1 < 59.0 && (p.runs[0].1 - p.runs[1].1 - p.size * LEADING).abs() < 1e-9);
        // Too many lines even at 4 points, or at a fixed size: refused.
        let many = vec![glyphs("line"); 20];
        assert!(multiline(many.clone(), space, m, 0.0, area, 1.0, 0).is_none());
        assert!(multiline(many[..4].to_vec(), space, m, 0.0, area, 1.0, 0).is_some());
        assert!(multiline(many[..4].to_vec(), space, m, 14.0, area, 1.0, 0).is_none());
        // Cleared text always fits.
        assert!(multiline(vec![Vec::new()], space, m, 40.0, area, 1.0, 0).is_some());
    }

    #[test]
    fn comb_cells() {
        // A character wider than its cell at the fixed size: refused.
        assert!(comb(glyphs("123"), 50, HELVETICA_METRICS, 10.0, AREA).is_none());
        let p = comb(glyphs("123"), 5, HELVETICA_METRICS, 10.0, AREA).unwrap();
        let cell = 198.0 / 5.0;
        let xs: Vec<f64> = p.runs.iter().map(|r| r.0).collect();
        let digit = 556.0 * 10.0 / 1000.0;
        for (i, x) in xs.iter().enumerate() {
            assert!((x - (1.0 + i as f64 * cell + (cell - digit) / 2.0)).abs() < 1e-9);
        }
    }

    #[test]
    fn list_rows_and_selection() {
        let items = vec![glyphs("a"), glyphs("b"), glyphs("c")];
        let area = Area {
            x: 1.0,
            y: 1.0,
            w: 98.0,
            h: 28.0,
        };
        // From the top index 1: rows b, c; c selected.
        let p = list(items, &[2], 1, HELVETICA_METRICS, 10.0, area, 1.0, 0);
        assert_eq!(p.runs.len(), 2);
        assert_eq!(p.highlights, [[1.0, 29.0 - 24.0, 98.0, 12.0]]);
    }

    #[test]
    fn width_tables() {
        let t = Widths::Table {
            first: 32,
            widths: vec![250.0, 333.0],
            missing: 500.0,
        };
        assert_eq!([t.of(32), t.of(33), t.of(34), t.of(10)], [250.0, 333.0, 500.0, 500.0]);
        assert_eq!(Widths::Fixed(600.0).of(b'W'), 600.0);
        assert_eq!(Widths::Helvetica.of(b'W'), 944.0);
    }
}
